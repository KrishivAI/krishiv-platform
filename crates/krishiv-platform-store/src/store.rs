// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The pools and the three entry points (the note's rules 1.1.1 to 1.1.3).
//!
//! Module code never sees a pool. A request's transaction comes from [`Store::workspace`] or
//! [`Store::organization`], which set `krishiv.org_id`, `krishiv.workspace_id` and `krishiv.sign_in_methods` with
//! `set_config(.., true)` as the transaction's first statement, so all end with it (also behind a pooler in
//! transaction mode). Work that crosses organizations uses [`Store::cross_organization`] or [`Store::position`]:
//! each connects as its own role through its own pool, and the policies that see every organization are granted
//! `TO` that role only. The partition functions run on a fourth pool of one connection, the housekeeping role's
//! ([`Store::partition_housekeeping`]).

use std::ops::{Deref, DerefMut};
use std::sync::Arc;

use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::{Connection, PgConnection, PgPool, Postgres, Transaction};
use uuid::Uuid;

use crate::StoreError;
use crate::install::InstallIdentity;
use crate::roles::Role;

/// The `install_settings` key of the install authority's root fingerprint (`computes.md` section 6.8).
pub const AUTHORITY_FINGERPRINT_KEY: &str = "install_authority.root_sha256";

/// How to reach the database as each pooled role. The migration owner has no pool: `migrate` connects by itself.
///
/// Its `Debug` prints the limits only: `PgConnectOptions`'s own prints the password.
#[derive(Clone)]
pub struct StoreConfig {
    /// The application role's connection.
    pub app: PgConnectOptions,
    /// The cross-organization role's connection.
    pub cross_org: PgConnectOptions,
    /// The relay's position role's connection.
    pub position: PgConnectOptions,
    /// The housekeeping role's connection: one, for the partition functions only.
    pub housekeeping: PgConnectOptions,
    /// Connections of the application pool.
    pub app_max_connections: u32,
    /// Connections of each of the two cross-organization pools. Each `LISTEN` holds one of them for the life of
    /// the process: the housekeeping loop's and, where the API serves operations, the waiting reads' (API1-1,
    /// `Operations::listen`).
    pub cross_org_max_connections: u32,
    /// How long a call waits for a connection of any pool (a free one, or a new one made and checked) before it
    /// fails with `PoolTimedOut`. The same for the four pools. Nothing refuses zero here (every acquire would then
    /// fail at once); `platformd`'s configuration, when it lands, will set it and refuse zero.
    pub acquire_timeout: std::time::Duration,
}

impl std::fmt::Debug for StoreConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StoreConfig")
            .field("app_max_connections", &self.app_max_connections)
            .field("cross_org_max_connections", &self.cross_org_max_connections)
            .field("acquire_timeout", &self.acquire_timeout)
            .finish_non_exhaustive()
    }
}

/// A pool's figures at one moment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PoolFigures {
    /// Its open connections, idle or in use.
    pub size: u32,
    /// Its idle connections.
    pub idle: u32,
    /// The most connections it opens.
    pub max: u32,
}

/// The store: the four pools. Cheap to clone.
#[derive(Debug, Clone)]
pub struct Store {
    app: PgPool,
    cross_org: PgPool,
    position: PgPool,
    housekeeping: PgPool,
    identities: Identities,
    /// The added sign-in methods, joined by commas.
    sign_in_methods: Arc<str>,
    /// The extensions whose links to people and teams count.
    directory_sources: Arc<[String]>,
}

/// Each pool's connection options with the role it must log in as, for [`Store::verify`]. Its `Debug` prints the
/// roles only (the options' own prints the password).
#[derive(Clone)]
struct Identities([(PgConnectOptions, Role); 4]);

impl std::fmt::Debug for Identities {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list()
            .entries(self.0.iter().map(|(_, role)| role.name()))
            .finish()
    }
}

/// A transaction scoped to one organization, and to one workspace or to the organization's root.
#[derive(Debug)]
pub struct TenantTx {
    tx: Transaction<'static, Postgres>,
}

/// A transaction of the cross-organization role (its policies see every organization).
#[derive(Debug)]
pub struct CrossOrgTx {
    tx: Transaction<'static, Postgres>,
}

/// A transaction of the relay's position role (the stamping step only).
#[derive(Debug)]
pub struct PositionTx {
    tx: Transaction<'static, Postgres>,
}

/// A transaction of the housekeeping role, which may only execute the three partition functions.
#[derive(Debug)]
pub struct HousekeepingTx {
    tx: Transaction<'static, Postgres>,
}

impl Store {
    /// Opens the four pools. Connections are made lazily, on first use.
    ///
    /// **Every new connection is checked before any pool hands it out**: it must be logged in as its pool's
    /// role (`session_user` and `current_user` both), that role must be neither a superuser nor bypass row
    /// security, and `row_security` must be `on`. A connection that fails is closed and the call that wanted
    /// it fails, so options that name the admin, or a role altered to `BYPASSRLS`, serve nothing. Call
    /// [`Store::verify`] before serving.
    #[must_use]
    pub fn connect_lazy(config: &StoreConfig) -> Self {
        let pool = |options: &PgConnectOptions, max: u32, role: Role| {
            PgPoolOptions::new()
                .max_connections(max)
                .acquire_timeout(config.acquire_timeout)
                .after_connect(move |conn, _meta| Box::pin(check_identity(conn, role)))
                .connect_lazy_with(options.clone())
        };
        Self {
            app: pool(&config.app, config.app_max_connections, Role::App),
            cross_org: pool(
                &config.cross_org,
                config.cross_org_max_connections,
                Role::CrossOrg,
            ),
            position: pool(
                &config.position,
                config.cross_org_max_connections,
                Role::Position,
            ),
            // One connection: one partition call at a time (each call is its own transaction).
            housekeeping: pool(&config.housekeeping, 1, Role::Housekeeping),
            identities: Identities([
                (config.app.clone(), Role::App),
                (config.cross_org.clone(), Role::CrossOrg),
                (config.position.clone(), Role::Position),
                (config.housekeeping.clone(), Role::Housekeeping),
            ]),
            sign_in_methods: Arc::from(""),
            directory_sources: Arc::from([]),
        }
    }

    /// Names the sign-in methods this program has besides OIDC. Every tenant transaction tells them to the database, so
    /// a provider of another method is no way in ([`crate::ways_in`]).
    ///
    /// # Errors
    /// [`StoreError::Refused`] for a name [`crate::ways_in::valid_method`] does not take, or one given twice.
    pub fn with_sign_in_methods(mut self, methods: &[&str]) -> Result<Self, StoreError> {
        for (at, method) in methods.iter().enumerate() {
            if !crate::ways_in::valid_method(method) || methods.iter().take(at).any(|m| m == method)
            {
                return Err(StoreError::Refused(format!(
                    "`{method}` is not a name for a sign-in method, or is taken"
                )));
            }
        }
        self.sign_in_methods = methods.join(",").into();
        Ok(self)
    }

    /// Names the extensions this program has, each of which may manage people and teams from a directory
    /// (`directory_links.source`). A link of another source has no effect.
    ///
    /// # Errors
    /// [`StoreError::Refused`] for a name [`crate::plugin::is_plugin_name`] does not take, or one given twice.
    pub fn with_directory_sources(mut self, sources: &[&str]) -> Result<Self, StoreError> {
        for (at, source) in sources.iter().enumerate() {
            if !crate::plugin::is_plugin_name(source)
                || sources.iter().take(at).any(|s| s == source)
            {
                return Err(StoreError::Refused(format!(
                    "`{source}` is not a name for a directory's source, or is taken"
                )));
            }
        }
        self.directory_sources = sources.iter().map(|s| (*s).to_owned()).collect();
        Ok(self)
    }

    /// The names of [`Store::with_directory_sources`].
    #[must_use]
    pub fn directory_sources(&self) -> &[String] {
        &self.directory_sources
    }

    /// Opens one connection with each pool's options and checks it as [`Store::connect_lazy`] says, then closes
    /// it (a direct connection, so the refusal is read at once: the pool retries a refused connection until its
    /// acquire timeout). `platformd` must call it at start, and `/readyz` must answer ready only after it passed
    /// (the wiring and its test come with `platformd`'s store set-up).
    ///
    /// # Errors
    /// [`StoreError::Schema`], naming the pool and what was found, when a connection is not its role's or the role
    /// may skip the policies; [`StoreError::Database`] when the database cannot be reached.
    pub async fn verify(&self) -> Result<(), StoreError> {
        for (options, role) in &self.identities.0 {
            let mut conn = PgConnection::connect_with(options).await?;
            let checked = check_identity(&mut conn, *role).await;
            // The refusal comes first: a close that fails after a refusal must not hide it.
            let closed = conn.close().await;
            match checked {
                Ok(()) => {}
                Err(sqlx::Error::Configuration(refusal)) => {
                    return Err(StoreError::Schema(format!(
                        "the {} pool: {refusal}",
                        role.name()
                    )));
                }
                Err(other) => return Err(other.into()),
            }
            closed?;
        }
        Ok(())
    }

    /// A transaction of one workspace of one organization.
    ///
    /// # Errors
    /// The database refused the connection or the settings.
    pub async fn workspace(
        &self,
        org_id: Uuid,
        workspace_id: Uuid,
    ) -> Result<TenantTx, StoreError> {
        self.tenant(org_id, Some(workspace_id)).await
    }

    /// The key that signs an OIDC sign-in's `state` ([`crate::install::OIDC_STATE_KEY`]), as the application role;
    /// `None` before an `init` that draws it.
    ///
    /// # Errors
    /// The database refused the read; [`StoreError::Schema`] for a stored value that is not 32 bytes of unpadded
    /// base64url.
    pub async fn oidc_state_key(&self) -> Result<Option<[u8; 32]>, StoreError> {
        let mut tx = self.app.begin().await?;
        let value: Option<String> =
            sqlx::query_scalar("SELECT value FROM install_settings WHERE key = $1")
                .bind(crate::install::OIDC_STATE_KEY)
                .fetch_optional(&mut *tx)
                .await?;
        tx.rollback().await?;
        value
            .map(|value| crate::install::decode_key(crate::install::OIDC_STATE_KEY, &value))
            .transpose()
    }

    /// The install's identity as `platformd init` wrote it in `install_settings`, read as the application role:
    /// the public `/auth/` routes find the open edition's one organization by it before any setting is made
    /// (`tenancy.md` section 4 rule 7). `None` before the first `init`.
    ///
    /// # Errors
    /// The database refused the read; [`StoreError::Schema`] for a stored id that is not a UUID, or an id without
    /// its region and cell.
    pub async fn install_identity(&self) -> Result<Option<InstallIdentity>, StoreError> {
        let mut tx = self.app.begin().await?;
        let rows: Vec<(String, String)> = sqlx::query_as(
            "SELECT key, value FROM install_settings WHERE key IN ('org_id', 'region', 'cell')",
        )
        .fetch_all(&mut *tx)
        .await?;
        tx.rollback().await?;
        let value = |key: &str| rows.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone());
        let Some(org) = value("org_id") else {
            return Ok(None);
        };
        let org_id = Uuid::parse_str(&org).map_err(|_| {
            StoreError::Schema(format!("install_settings org_id `{org}` is not a UUID"))
        })?;
        match (value("region"), value("cell")) {
            (Some(region), Some(cell)) => Ok(Some(InstallIdentity {
                org_id,
                region,
                cell,
            })),
            _ => Err(StoreError::Schema(
                "install_settings has org_id without its region and cell".to_owned(),
            )),
        }
    }

    /// The published verification keys of `issuer` (`signing_keys` in `next`, `current` or `previous`), as
    /// `(kid, SEC1 public key)`, read as the application role in a transaction of its own.
    ///
    /// # Errors
    /// The database refused the connection or the read.
    pub async fn verification_keys(
        &self,
        issuer: &str,
    ) -> Result<Vec<(String, Vec<u8>)>, StoreError> {
        let mut tx = self.app.begin().await?;
        let rows = sqlx::query_as(
            "SELECT kid, public_key FROM signing_keys \
             WHERE issuer = $1 AND state IN ('next', 'current', 'previous') ORDER BY kid",
        )
        .bind(issuer)
        .fetch_all(&mut *tx)
        .await?;
        tx.rollback().await?;
        Ok(rows)
    }

    /// Records a failed sign-in with no organization (before `init`, or before the setup link is redeemed) in
    /// `install_audit_records`, as the application role, in its own transaction, counted against the caps.4 (the
    /// install, 1,000 a minute; the source address, 100; the address and the name tried, 10) and written only when
    /// none is reached. `name_hash` is the SHA-256 of the name tried's `email_key` (the name itself is never
    /// kept). Answers whether the row was written (`false`: a cap of section 5.4 was reached and the try is only
    /// counted).
    ///
    /// # Errors
    /// The record's checks refused it, or the database refused a statement or the commit (nothing is kept).
    pub async fn record_install_sign_in(
        &self,
        record: &crate::records::audit::AuditRecord<'_>,
        source_address: Option<std::net::IpAddr>,
        name_hash: &[u8; 32],
    ) -> Result<bool, StoreError> {
        let tx = self.app.begin().await?;
        crate::records::audit::write_install_sign_in(tx, record, source_address, name_hash).await
    }

    /// Records an install event with no organization (`install_authority.create`) in `install_audit_records`, as
    /// the application role, in its own transaction. Not counted against the sign-in caps.
    ///
    /// # Errors
    /// The record's checks refused it, or the database refused the insert or the commit (nothing is kept).
    pub async fn record_install_event(
        &self,
        record: &crate::records::audit::AuditRecord<'_>,
    ) -> Result<(), StoreError> {
        let tx = self.app.begin().await?;
        crate::records::audit::write_install(tx, record).await
    }

    /// The install authority's root fingerprint as the install keeps it (`install_settings` key
    /// [`AUTHORITY_FINGERPRINT_KEY`], never aged out), read as the application role. `None` before one is set.
    ///
    /// # Errors
    /// The database refused the connection or the query.
    pub async fn install_authority_fingerprint(&self) -> Result<Option<String>, StoreError> {
        Ok(
            sqlx::query_scalar("SELECT value FROM install_settings WHERE key = $1")
                .bind(AUTHORITY_FINGERPRINT_KEY)
                .fetch_optional(&self.app)
                .await?,
        )
    }

    /// The database server's clock (`clock_timestamp()`), read as the application role: a second opinion on this
    /// machine's clock when the two run on different machines.
    ///
    /// # Errors
    /// The database refused the connection or the query.
    pub async fn database_now(&self) -> Result<jiff::Timestamp, StoreError> {
        let micros: i64 =
            sqlx::query_scalar("SELECT (extract(epoch FROM clock_timestamp()) * 1000000)::bigint")
                .fetch_one(&self.app)
                .await?;
        jiff::Timestamp::from_microsecond(micros)
            .map_err(|e| StoreError::Database(sqlx::Error::Decode(Box::new(e))))
    }

    /// Sets the install authority's root fingerprint (once: a value already there is kept) and writes `record`
    /// (an install record) in **one transaction** of the application role. Returns the fingerprint the install
    /// keeps; when it is not `fingerprint` (another authority was set first) nothing is written.
    ///
    /// # Errors
    /// The record's checks refused it, or the database refused the function, the insert or the commit (nothing is
    /// kept).
    pub async fn record_install_authority(
        &self,
        fingerprint: &str,
        record: &crate::records::audit::AuditRecord<'_>,
    ) -> Result<String, StoreError> {
        let mut tx = self.app.begin().await?;
        let kept: String = sqlx::query_scalar("SELECT install_authority_fingerprint_set($1)")
            .bind(fingerprint)
            .fetch_one(&mut *tx)
            .await?;
        if kept != fingerprint {
            tx.rollback().await?;
            return Ok(kept);
        }
        crate::records::audit::write_install(tx, record).await?;
        Ok(kept)
    }

    /// Writes `record`, an install record whose `details.program_ca_sha256` is `program_ca_sha256`, unless a record of
    /// its action names that certificate already. Returns whether it was written. Two callers at once (two processes
    /// of one install) write one: the check and the insert are under one advisory lock, held to the commit.
    ///
    /// # Errors
    /// The record's checks refused it, or the database refused the lock, the read, the insert or the commit (nothing
    /// is kept).
    pub async fn record_install_renewal(
        &self,
        program_ca_sha256: &str,
        record: &crate::records::audit::AuditRecord<'_>,
    ) -> Result<bool, StoreError> {
        let mut tx = self.app.begin().await?;
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('install_authority.renew', 0))")
            .execute(&mut *tx)
            .await?;
        // The application role inserts install records and reads none; the cross-organization role reads them. Each
        // statement sees what committed before it, so a record of the lock's last holder is seen here.
        let there: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM install_audit_records \
             WHERE action = $1 AND details->>'program_ca_sha256' = $2)",
        )
        .bind(record.action)
        .bind(program_ca_sha256)
        .fetch_one(&self.cross_org)
        .await?;
        if there {
            tx.rollback().await?;
            return Ok(false);
        }
        crate::records::audit::write_install(tx, record).await?;
        Ok(true)
    }

    /// Writes `record`, an install record that says in its `details` how its object is now, unless the newest record
    /// of its action and object says the same. Returns whether it was written. Two callers at once (two processes of
    /// one install) write one: the check and the insert are under one advisory lock per action, held to the commit.
    ///
    /// # Errors
    /// The record has no object id, its checks refused it, or the database refused the lock, the read, the insert or
    /// the commit (nothing is kept).
    pub async fn record_install_state(
        &self,
        record: &crate::records::audit::AuditRecord<'_>,
    ) -> Result<bool, StoreError> {
        let Some((kind, id)) = record.object.and_then(|o| Some((o.kind, o.id?))) else {
            return Err(StoreError::Refused(
                "a record of a state names the object it is of".to_owned(),
            ));
        };
        let (keys, values): (Vec<&str>, Vec<&str>) = record.details.iter().copied().unzip();
        let mut tx = self.app.begin().await?;
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('install_state.' || $1, 0))")
            .bind(record.action)
            .execute(&mut *tx)
            .await?;
        // Read as the cross-organization role, as in `record_install_renewal`.
        let same: Option<bool> = sqlx::query_scalar(
            "SELECT coalesce(details, '{}') = (SELECT coalesce(jsonb_object_agg(k, v), '{}') \
                               FROM unnest($4::text[], $5::text[]) AS d (k, v)) \
             FROM install_audit_records WHERE action = $1 AND object_kind = $2 AND object_id = $3 \
             ORDER BY at DESC, id DESC LIMIT 1",
        )
        .bind(record.action)
        .bind(kind)
        .bind(id)
        .bind(keys)
        .bind(values)
        .fetch_optional(&self.cross_org)
        .await?;
        if same == Some(true) {
            tx.rollback().await?;
            return Ok(false);
        }
        crate::records::audit::write_install(tx, record).await?;
        Ok(true)
    }

    /// The `details.root_sha256` of the newest `install_audit_records` row with action `action` (the install
    /// authority's fingerprint, `computes.md` section 6.8), read as the cross-organization role. `None` when there is
    /// no such row (or retention dropped it), `Some(None)` when the newest has no fingerprint.
    ///
    /// # Errors
    /// The database refused the connection or the query.
    pub async fn install_event_fingerprint(
        &self,
        action: &str,
    ) -> Result<Option<Option<String>>, StoreError> {
        let row: Option<(Option<String>,)> = sqlx::query_as(
            "SELECT details->>'root_sha256' FROM install_audit_records WHERE action = $1 ORDER BY at DESC, id DESC \
             LIMIT 1",
        )
        .bind(action)
        .fetch_optional(&self.cross_org)
        .await?;
        Ok(row.map(|(f,)| f))
    }

    /// The app pool's figures now (the pool requests use), for the system health's database part.
    #[must_use]
    pub fn app_pool_figures(&self) -> PoolFigures {
        PoolFigures {
            size: self.app.size(),
            idle: u32::try_from(self.app.num_idle()).unwrap_or(u32::MAX),
            max: self.app.options().get_max_connections(),
        }
    }

    /// A transaction of an organization's root: it sees the organization's tables and no workspace table.
    ///
    /// # Errors
    /// The database refused the connection or the settings.
    pub async fn organization(&self, org_id: Uuid) -> Result<TenantTx, StoreError> {
        self.tenant(org_id, None).await
    }

    async fn tenant(
        &self,
        org_id: Uuid,
        workspace_id: Option<Uuid>,
    ) -> Result<TenantTx, StoreError> {
        let mut tx = self.app.begin().await?;
        let org = org_id.to_string();
        let workspace = workspace_id.map(|w| w.to_string()).unwrap_or_default();
        sqlx::query!(
            "SELECT set_config('krishiv.org_id', $1, true) AS org, \
             set_config('krishiv.workspace_id', $2, true) AS workspace, \
             set_config('krishiv.sign_in_methods', $3, true) AS methods",
            org,
            workspace,
            &*self.sign_in_methods,
        )
        .fetch_one(&mut *tx)
        .await?;
        Ok(TenantTx { tx })
    }

    /// A transaction of the cross-organization role. **Every call site is listed by a test** (rule 1.1.3), so a
    /// new one is seen in review.
    ///
    /// # Errors
    /// The database refused the connection.
    pub async fn cross_organization(&self) -> Result<CrossOrgTx, StoreError> {
        Ok(CrossOrgTx {
            tx: self.cross_org.begin().await?,
        })
    }

    /// The application role's pool, for the report token's lookup only: it runs before the organization is known, so no
    /// tenant transaction can hold it.
    pub(crate) fn app_pool(&self) -> &PgPool {
        &self.app
    }

    /// One connection of the application role outside the pool, checked as the pool's are, for a lock of a session.
    pub(crate) async fn app_connection(&self) -> Result<PgConnection, StoreError> {
        let mut conn = PgConnection::connect_with(&self.app.connect_options()).await?;
        check_identity(&mut conn, Role::App).await?;
        Ok(conn)
    }

    /// The cross-organization pool, for the queue's `LISTEN` connection only.
    pub(crate) fn cross_org_pool(&self) -> &PgPool {
        &self.cross_org
    }

    /// A transaction of the relay's position role, for the stamping step only. Listed by the same test.
    ///
    /// # Errors
    /// The database refused the connection.
    pub async fn position(&self) -> Result<PositionTx, StoreError> {
        Ok(PositionTx {
            tx: self.position.begin().await?,
        })
    }

    /// A transaction of the housekeeping role, for the partition functions (`records_partition_ensure`,
    /// `_candidates`, `_drop`) only, one call a transaction. Listed by the same test.
    ///
    /// # Errors
    /// The database refused the connection.
    pub async fn partition_housekeeping(&self) -> Result<HousekeepingTx, StoreError> {
        Ok(HousekeepingTx {
            tx: self.housekeeping.begin().await?,
        })
    }
}

macro_rules! transaction_wrapper {
    ($name:ident) => {
        impl $name {
            /// Commits the transaction.
            ///
            /// # Errors
            /// The database refused the commit.
            pub async fn commit(self) -> Result<(), StoreError> {
                Ok(self.tx.commit().await?)
            }

            /// Rolls the transaction back (dropping it does the same, without waiting).
            ///
            /// # Errors
            /// The database refused the rollback.
            pub async fn rollback(self) -> Result<(), StoreError> {
                Ok(self.tx.rollback().await?)
            }
        }

        impl Deref for $name {
            type Target = PgConnection;
            fn deref(&self) -> &PgConnection {
                &self.tx
            }
        }

        impl DerefMut for $name {
            fn deref_mut(&mut self) -> &mut PgConnection {
                &mut self.tx
            }
        }
    };
}

transaction_wrapper!(TenantTx);
transaction_wrapper!(CrossOrgTx);
transaction_wrapper!(PositionTx);
transaction_wrapper!(HousekeepingTx);

/// The check every new pooled connection passes (see [`Store::connect_lazy`]). A refusal is
/// `sqlx::Error::Configuration`, which [`Store::verify`] reads back as [`StoreError::Schema`].
async fn check_identity(conn: &mut PgConnection, role: Role) -> Result<(), sqlx::Error> {
    let row: (String, String, Option<bool>, Option<bool>, String, Option<String>) = sqlx::query_as(
        "SELECT session_user::text, current_user::text, r.rolsuper, r.rolbypassrls, \
                current_setting('row_security'), \
                (SELECT string_agg(g.rolname::text, ', ' ORDER BY g.rolname) \
                 FROM pg_auth_members m JOIN pg_roles g ON g.oid = m.roleid WHERE m.member = r.oid) \
         FROM (SELECT 1) AS one LEFT JOIN pg_roles r ON r.rolname = current_user",
    )
    .fetch_one(&mut *conn)
    .await?;
    let (session, current, superuser, bypass, row_security, member_of) = row;
    let expected = role.name();
    let refusal = if session != expected || current != expected {
        Some(format!(
            "connected as {session} (current {current}), not as {expected}"
        ))
    } else if superuser != Some(false) || bypass != Some(false) {
        Some(format!(
            "{expected} is a superuser or bypasses row security"
        ))
    } else if row_security != "on" {
        Some(format!("row_security is {row_security}, not on"))
    } else {
        // A policy or grant `TO` a role applies to every role with its privileges, so a membership granted after
        // the last migration (`GRANT krishiv_platform_xorg TO krishiv_platform_app`, `pg_read_all_data`, a
        // provider's admin role) would open the wall with nothing said (review 9e8c41a06).
        member_of.map(|granted| format!("{expected} is a member of {granted}"))
    };
    match refusal {
        None => Ok(()),
        Some(text) => Err(sqlx::Error::Configuration(text.into())),
    }
}
