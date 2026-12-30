// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Krishiv Data Platform test harness (test-only; PF0-8; the note's rule 1.1.6).
//!
//! [`TestDb::new`] makes a fresh database on a real Postgres, owned by the migration owner, with the five roles of
//! [`krishiv_platform_store::roles`] and every migration applied, and returns a [`Store`] whose pools connect as
//! the real roles. **A missing Postgres is a failure, never a skip:** without `KRISHIV_PLATFORM_TEST_DATABASE_URL`
//! (a superuser's URL; `cargo xtask dev` prints it) every database test fails with a message that says so.

pub mod catalog;
mod clock;

pub use clock::ManualClock;

use jiff::Timestamp;
use sqlx::postgres::PgConnectOptions;
use sqlx::{Connection, Executor, PgConnection};
use uuid::Uuid;

use krishiv_platform_store::migrate::{self, Release};
use krishiv_platform_store::roles::{BOOTSTRAP_SQL, Role};
use krishiv_platform_store::{Store, StoreConfig, StoreError};

/// The variable that names the test Postgres.
pub const DATABASE_URL_VAR: &str = "KRISHIV_PLATFORM_TEST_DATABASE_URL";

/// The password every role gets in a test cluster. Test clusters only: never an install's.
const TEST_PASSWORD: &str = "krishiv-platform-test";

/// The harness's lock: roles belong to the cluster, and one test at a time makes them and the template.
const HARNESS_LOCK: &str = "SELECT pg_advisory_lock(7341001)";
const HARNESS_UNLOCK: &str = "SELECT pg_advisory_unlock(7341001)";

/// Every [`TestDb`] holds this lock shared for its life; [`TestDb::altering_roles`] holds it exclusively, so a test
/// that alters one of the five cluster-wide roles never runs beside a test that relies on them.
const ROLES_SHARED: &str = "SELECT pg_advisory_lock_shared(7341002)";
const ROLES_EXCLUSIVE: &str = "SELECT pg_advisory_lock(7341002)";

/// The comment a [`TestDb`]'s database gets: its lock session carries the database's name as `application_name`,
/// and once no session does (the test ended, or its process was killed) the next [`TestDb`] drops it.
const TEST_DB_MARK: &str = "krishiv-platform: test database, dropped once its session ends";

/// The most ended test databases one [`TestDb`] drops (a drop takes a few hundred milliseconds under the harness's
/// lock). Each test leaves at most one, so a batch above one also drains a cluster full of them, a few per test.
const REAP_BATCH: i64 = 4;

/// A test database of an older harness carries no [`TEST_DB_MARK`] and no named session; it is dropped once no
/// session is connected to it and it is older than this, so a test of an older checkout running beside this one on
/// the same cluster keeps its database.
const UNMARKED_AGE: &str = "1 hour";

/// The release the harness migrates as. The first migration set is release 0.1.
pub const TEST_RELEASE: Release = Release::new(0, 1);

/// What went wrong setting up a test database.
#[derive(Debug, thiserror::Error)]
pub enum TestkitError {
    /// The variable is not set: database tests fail rather than skip.
    #[error(
        "{DATABASE_URL_VAR} is not set: database tests need a real Postgres and fail without one \
         (run `cargo xtask dev up`, or point it at a Postgres superuser's URL)"
    )]
    NoDatabase,
    /// The URL could not be read.
    #[error("{DATABASE_URL_VAR}: {0}")]
    Url(sqlx::Error),
    /// The database refused a statement of the harness.
    #[error("test database: {0}")]
    Database(#[from] sqlx::Error),
    /// The store refused (a migration, a schema check).
    #[error("store: {0}")]
    Store(#[from] StoreError),
}

/// A fresh, migrated database of its own. **One per test:** each holds the roles lock shared until it is dropped,
/// and a second one asked for while [`TestDb::altering_roles`] waits would wait behind it for good.
#[derive(Debug)]
pub struct TestDb {
    /// The database's name.
    pub name: String,
    admin: PgConnectOptions,
    /// The store over the real application, cross-organization and position roles.
    pub store: Store,
    /// The session holding the roles lock (shared, or exclusive for [`TestDb::altering_roles`]); dropping it ends
    /// the session and frees the lock.
    _roles: PgConnection,
}

impl TestDb {
    /// Makes the roles (once per cluster), a new database owned by the migration owner, applies every migration
    /// as that owner, and opens the store.
    ///
    /// # Errors
    /// [`TestkitError::NoDatabase`] without the variable; any refusal of the database otherwise.
    pub async fn new() -> Result<Self, TestkitError> {
        Self::make(true, ROLES_SHARED).await
    }

    /// A migrated database for a test that alters one of the five roles (and alters it back before it ends): it
    /// waits until no other [`TestDb`] is alive, and every other waits until it is dropped. A run killed in such a
    /// test leaves the role altered on the cluster, and the next run fails in `migrate()` naming it; put it back as
    /// the superuser, e.g. `ALTER ROLE krishiv_platform_app NOBYPASSRLS`.
    ///
    /// # Errors
    /// As [`TestDb::new`].
    pub async fn altering_roles() -> Result<Self, TestkitError> {
        Self::make(true, ROLES_EXCLUSIVE).await
    }

    /// The same database, with no migration applied.
    ///
    /// # Errors
    /// As [`TestDb::new`].
    pub async fn empty() -> Result<Self, TestkitError> {
        Self::make(false, ROLES_SHARED).await
    }

    /// A migrated database is a copy of a template migrated once per cluster and migration
    /// set; an empty one is made from scratch.
    async fn make(migrated: bool, roles_lock: &'static str) -> Result<Self, TestkitError> {
        let url = std::env::var(DATABASE_URL_VAR).map_err(|_| TestkitError::NoDatabase)?;
        let admin: PgConnectOptions = url.parse().map_err(TestkitError::Url)?;
        let name = format!("krishiv_test_{}", Uuid::new_v4().simple());
        // The lock session names the database before it exists, so no other `TestDb` ever sees it unnamed.
        let mut roles =
            PgConnection::connect_with(&admin.clone().database("postgres").application_name(&name))
                .await?;
        roles.execute(roles_lock).await?;
        let mut conn = PgConnection::connect_with(&admin.clone().database("postgres")).await?;
        // Roles belong to the cluster, and tests make databases in parallel: one at a time makes the roles.
        conn.execute(HARNESS_LOCK).await?;
        let made = match prepare(&mut conn, &admin, migrated).await {
            Ok(template) => reap_ended(&mut conn, REAP_BATCH, UNMARKED_AGE)
                .await
                .map(|()| template),
            Err(e) => Err(e),
        };
        conn.execute(HARNESS_UNLOCK).await?;
        let template = made?;
        let create = match &template {
            Some(t) => format!(
                "CREATE DATABASE {name} TEMPLATE {t} OWNER {}",
                Role::Owner.name()
            ),
            None => format!("CREATE DATABASE {name} OWNER {}", Role::Owner.name()),
        };
        conn.execute(sqlx::AssertSqlSafe(create)).await?;
        let mark = format!("COMMENT ON DATABASE {name} IS '{TEST_DB_MARK}'");
        conn.execute(sqlx::AssertSqlSafe(mark)).await?;
        conn.close().await?;
        let db_admin = admin.database(&name);
        let store = Store::connect_lazy(&StoreConfig {
            app: role_options(&db_admin, Role::App),
            cross_org: role_options(&db_admin, Role::CrossOrg),
            position: role_options(&db_admin, Role::Position),
            housekeeping: role_options(&db_admin, Role::Housekeeping),
            app_max_connections: 4,
            // The jobs loops hold two for their `LISTEN`s.
            cross_org_max_connections: 4,
            acquire_timeout: std::time::Duration::from_secs(30),
        });
        Ok(Self {
            name,
            admin: db_admin,
            store,
            _roles: roles,
        })
    }

    /// The connection options of one role on this database.
    #[must_use]
    pub fn options(&self, role: Role) -> PgConnectOptions {
        role_options(&self.admin, role)
    }

    /// The superuser's connection options on this database.
    #[must_use]
    pub fn admin_options(&self) -> PgConnectOptions {
        self.admin.clone()
    }

    /// A direct connection as one role.
    ///
    /// # Errors
    /// The database refused the connection.
    pub async fn connect(&self, role: Role) -> Result<PgConnection, TestkitError> {
        Ok(PgConnection::connect_with(&self.options(role)).await?)
    }

    /// A direct connection as the superuser of the variable, on this database (for fixtures and catalog reads).
    ///
    /// # Errors
    /// The database refused the connection.
    pub async fn connect_admin(&self) -> Result<PgConnection, TestkitError> {
        Ok(PgConnection::connect_with(&self.admin).await?)
    }

    /// Holds the install as a restore at `at` leaves it, without the changes a restore makes to the rows.
    ///
    /// # Errors
    /// The database refused the row: the install is held already.
    pub async fn hold(&self, at: Timestamp) -> Result<(), TestkitError> {
        let mut admin = self.connect_admin().await?;
        sqlx::query(
            "INSERT INTO restore_epoch (restored_at, restored_to, kind) \
             VALUES ($1::text::timestamptz, $1::text::timestamptz, 'restored')",
        )
        .bind(at.to_string())
        .execute(&mut admin)
        .await?;
        Ok(admin.close().await?)
    }

    /// Ends the hold at `at`, which is not before its start.
    ///
    /// # Errors
    /// The database refused the time.
    pub async fn release(&self, at: Timestamp) -> Result<(), TestkitError> {
        let mut admin = self.connect_admin().await?;
        sqlx::query(
            "UPDATE restore_epoch SET released_at = $1::text::timestamptz WHERE released_at IS NULL",
        )
        .bind(at.to_string())
        .execute(&mut admin)
        .await?;
        Ok(admin.close().await?)
    }

    /// Fixes the minute denials are counted in (`records_denial_minute()`) to the database clock's current one, in
    /// this database only, and answers it in seconds since the epoch. Every denial counted afterwards lands in that minute however long the
    /// calls take, so a case never splits over two minutes on a slow runner. The replacement keeps the function's
    /// owner, grants, `SECURITY DEFINER` and `search_path`; the migrations' definition reads the clock per denial.
    ///
    /// # Errors
    /// The database refused the read or the replacement.
    pub async fn freeze_denial_minute(&self) -> Result<i64, TestkitError> {
        let mut admin = self.connect_admin().await?;
        let minute: i64 = sqlx::query_scalar(
            "SELECT extract(epoch FROM date_trunc('minute', clock_timestamp()))::bigint",
        )
        .fetch_one(&mut admin)
        .await?;
        admin
            .execute(sqlx::AssertSqlSafe(format!(
                "CREATE OR REPLACE FUNCTION records_denial_minute() RETURNS timestamptz LANGUAGE sql \
                 SECURITY DEFINER SET search_path = pg_catalog, public, pg_temp \
                 AS $fn$ SELECT to_timestamp({minute}) $fn$"
            )))
            .await?;
        admin.close().await?;
        Ok(minute)
    }
}

/// Makes the roles and, for a migrated database, the template of this migration set unless a finished one exists.
/// Runs under the harness's advisory lock. Returns the template's name.
async fn prepare(
    conn: &mut PgConnection,
    admin: &PgConnectOptions,
    migrated: bool,
) -> Result<Option<String>, TestkitError> {
    bootstrap(conn).await?;
    if !migrated {
        return Ok(None);
    }
    let template = template_name(conn).await?;
    template_ready(conn, admin, &template).await?;
    Ok(Some(template))
}

/// The template's name: the migration set's fingerprint and the database's UTC date, `krishiv_tmpl_<fingerprint>_
/// <yyyymmdd>`. The date is in the name because a migration's work can depend on the day it runs (the
/// `records_history` migration makes the partitions of today-8 to today+8, UTC): a template migrated yesterday and
/// copied today would hold yesterday's window. The date is the database's (the clock the migrations read), not this
/// process's.
pub(crate) async fn template_name(conn: &mut PgConnection) -> Result<String, TestkitError> {
    let day: String =
        sqlx::query_scalar("SELECT to_char((now() AT TIME ZONE 'UTC')::date, 'YYYYMMDD')")
            .fetch_one(&mut *conn)
            .await?;
    Ok(format!("krishiv_tmpl_{}_{day}", migrate::fingerprint()))
}

/// The comment a template gets once every migration is applied to it; a template without it (a run killed or
/// panicked half-way) is dropped and made again, never copied.
const TEMPLATE_DONE: &str = "krishiv-platform: migrated";

/// Makes `template` a fully migrated database unless it already is one. Runs under the harness's lock.
async fn template_ready(
    conn: &mut PgConnection,
    admin: &PgConnectOptions,
    template: &str,
) -> Result<(), TestkitError> {
    let state: Option<Option<String>> = sqlx::query_scalar(
        "SELECT shobj_description(oid, 'pg_database') FROM pg_database WHERE datname = $1",
    )
    .bind(template)
    .fetch_optional(&mut *conn)
    .await?;
    match state {
        Some(Some(comment)) if comment == TEMPLATE_DONE => return Ok(()),
        Some(_) => {
            let drop = format!("DROP DATABASE {template} WITH (FORCE)");
            conn.execute(sqlx::AssertSqlSafe(drop)).await?;
        }
        None => {}
    }
    let create = format!("CREATE DATABASE {template} OWNER {}", Role::Owner.name());
    conn.execute(sqlx::AssertSqlSafe(create)).await?;
    let owner = role_options(&admin.clone().database(template), Role::Owner);
    if let Err(e) = migrate::migrate(&owner, TEST_RELEASE, TEST_RELEASE).await {
        // Not needed for safety (no comment, so no reuse), only to leave no database behind.
        let drop = format!("DROP DATABASE {template} WITH (FORCE)");
        conn.execute(sqlx::AssertSqlSafe(drop)).await?;
        return Err(e.into());
    }
    let done = format!("COMMENT ON DATABASE {template} IS '{TEMPLATE_DONE}'");
    conn.execute(sqlx::AssertSqlSafe(done)).await?;
    drop_old_templates(conn).await
}

/// Drops this migration set's templates of days before yesterday (UTC, the database's clock), so a long-lived
/// development cluster does not gain one a day. Yesterday's stays: a run that crossed midnight may still copy it.
async fn drop_old_templates(conn: &mut PgConnection) -> Result<(), TestkitError> {
    let old: Vec<String> = sqlx::query_scalar(
        "SELECT datname::text FROM pg_database \
         WHERE datname ~ ('^krishiv_tmpl_' || $1 || '_[0-9]{8}$') \
           AND to_date(right(datname, 8), 'YYYYMMDD') < (now() AT TIME ZONE 'UTC')::date - 1 \
         ORDER BY 1",
    )
    .bind(migrate::fingerprint())
    .fetch_all(&mut *conn)
    .await?;
    for name in old {
        let drop = format!("DROP DATABASE {name} WITH (FORCE)");
        conn.execute(sqlx::AssertSqlSafe(drop)).await?;
    }
    Ok(())
}

/// Drops up to `batch` ([`REAP_BATCH`]) test databases whose test has ended: a marked one that no session names (its
/// [`TestDb`] was dropped, or its process died), and an unmarked one of an older harness that nobody is connected to
/// and that is older than `unmarked_age` ([`UNMARKED_AGE`], a Postgres interval). Marked ones go first. Runs under the
/// harness's lock, so two `TestDb`s never drop the same one. A database being dropped by another session has no
/// directory for a moment: its age is then NULL and it is skipped.
/// Reads the database's age from its directory, so the variable's URL must be a superuser's (as the module says).
pub(crate) async fn reap_ended(
    conn: &mut PgConnection,
    batch: i64,
    unmarked_age: &str,
) -> Result<(), TestkitError> {
    let ended: Vec<String> = sqlx::query_scalar(
        "SELECT d.datname::text FROM pg_database d \
         WHERE d.datname ~ '^krishiv_test_[0-9a-f]{32}$' \
           AND NOT EXISTS (SELECT 1 FROM pg_stat_activity a WHERE a.application_name = d.datname) \
           AND (shobj_description(d.oid, 'pg_database') IS NOT DISTINCT FROM $1 \
                OR (shobj_description(d.oid, 'pg_database') IS NULL \
                    AND NOT EXISTS (SELECT 1 FROM pg_stat_activity a WHERE a.datid = d.oid) \
                    AND (pg_stat_file('base/' || d.oid || '/PG_VERSION', true)).modification \
                        < now() - $3::interval)) \
         ORDER BY shobj_description(d.oid, 'pg_database') IS NULL, 1 LIMIT $2",
    )
    .bind(TEST_DB_MARK)
    .bind(batch)
    .bind(unmarked_age)
    .fetch_all(&mut *conn)
    .await?;
    for name in ended {
        let drop = format!("DROP DATABASE IF EXISTS {name} WITH (FORCE)");
        conn.execute(sqlx::AssertSqlSafe(drop)).await?;
    }
    Ok(())
}

async fn bootstrap(conn: &mut PgConnection) -> Result<(), TestkitError> {
    conn.execute(BOOTSTRAP_SQL).await?;
    for role in Role::ALL.into_iter().chain([Role::Backup]) {
        // The backup role is made without a login.
        let alter = format!(
            "ALTER ROLE {} LOGIN PASSWORD '{TEST_PASSWORD}'",
            role.name()
        );
        conn.execute(sqlx::AssertSqlSafe(alter)).await?;
    }
    Ok(())
}

fn role_options(admin: &PgConnectOptions, role: Role) -> PgConnectOptions {
    admin.clone().username(role.name()).password(TEST_PASSWORD)
}

#[cfg(test)]
mod tests {
    use super::{DATABASE_URL_VAR, TEMPLATE_DONE, TestkitError, template_ready};
    use sqlx::postgres::PgConnectOptions;
    use sqlx::{Connection, Executor, PgConnection};
    use uuid::Uuid;

    /// Making a template drops the same migration set's templates of days before yesterday, and keeps yesterday's.
    #[tokio::test]
    async fn templates_older_than_yesterday_are_dropped() -> Result<(), Box<dyn std::error::Error>>
    {
        let db = super::TestDb::new().await?;
        let mut conn = db.connect_admin().await?;
        let fingerprint = krishiv_platform_store::migrate::fingerprint();
        let old = format!("krishiv_tmpl_{fingerprint}_20000101");
        let yesterday: String = sqlx::query_scalar(
            "SELECT 'krishiv_tmpl_' || $1 || '_' || to_char((now() AT TIME ZONE 'UTC')::date - 1, 'YYYYMMDD')",
        )
        .bind(&fingerprint)
        .fetch_one(&mut conn)
        .await?;
        // Yesterday's may be a real template another test process is still copying: made only when missing, never
        // dropped unless this test made it. The 2000-01-01 one is never real.
        let exists = "SELECT EXISTS (SELECT 1 FROM pg_database WHERE datname = $1)";
        let made_yesterday = !sqlx::query_scalar::<_, bool>(exists)
            .bind(&yesterday)
            .fetch_one(&mut conn)
            .await?;
        if made_yesterday {
            conn.execute(sqlx::AssertSqlSafe(format!("CREATE DATABASE {yesterday}")))
                .await?;
        }
        if !sqlx::query_scalar::<_, bool>(exists)
            .bind(&old)
            .fetch_one(&mut conn)
            .await?
        {
            conn.execute(sqlx::AssertSqlSafe(format!("CREATE DATABASE {old}")))
                .await?;
        }
        super::drop_old_templates(&mut conn).await?;
        let left: Vec<String> = sqlx::query_scalar(
            "SELECT datname::text FROM pg_database WHERE datname = ANY($1) ORDER BY 1",
        )
        .bind([old.clone(), yesterday.clone()])
        .fetch_all(&mut conn)
        .await?;
        assert_eq!(left, std::slice::from_ref(&yesterday));
        if made_yesterday {
            conn.execute(sqlx::AssertSqlSafe(format!("DROP DATABASE {yesterday}")))
                .await?;
        }
        conn.close().await?;
        Ok(())
    }

    /// A template is named for the UTC day the database sees, so one made yesterday is never copied today, and a
    /// database made now is a copy of today's finished template.
    #[tokio::test]
    async fn the_template_is_named_for_the_database_utc_day()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut db = super::TestDb::new().await?;
        let mut conn = db.connect_admin().await?;
        let mut day: String =
            sqlx::query_scalar("SELECT to_char((now() AT TIME ZONE 'UTC')::date, 'YYYYMMDD')")
                .fetch_one(&mut conn)
                .await?;
        let made: bool =
            sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM pg_database WHERE datname = $1)")
                .bind(super::template_name(&mut conn).await?)
                .fetch_one(&mut conn)
                .await?;
        if !made {
            // UTC midnight passed between the database's copy and the name: today's template is made by the next.
            conn.close().await?;
            db = super::TestDb::new().await?;
            conn = db.connect_admin().await?;
            day =
                sqlx::query_scalar("SELECT to_char((now() AT TIME ZONE 'UTC')::date, 'YYYYMMDD')")
                    .fetch_one(&mut conn)
                    .await?;
        }
        let name = super::template_name(&mut conn).await?;
        assert_eq!(
            name,
            format!(
                "krishiv_tmpl_{}_{day}",
                krishiv_platform_store::migrate::fingerprint()
            )
        );
        let comment: Option<String> = sqlx::query_scalar(
            "SELECT shobj_description(oid, 'pg_database') FROM pg_database WHERE datname = $1",
        )
        .bind(&name)
        .fetch_one(&mut conn)
        .await?;
        conn.close().await?;
        assert_eq!(comment.as_deref(), Some(TEMPLATE_DONE));
        Ok(())
    }

    /// CI runs this test alone before the timed run (`.github/workflows/ci.yml`, step "test template"), so the
    /// template of this migration set exists before any test of the run waits for the harness's lock: made by the
    /// first test of the run instead, it holds that lock while it migrates, and on a loaded runner the waiting tests
    /// passed nextest's 60 seconds before their own work began.
    #[tokio::test]
    async fn the_template_of_this_migration_set_is_made() -> Result<(), Box<dyn std::error::Error>>
    {
        let db = super::TestDb::new().await?;
        let mut conn = db.connect_admin().await?;
        let template: Option<String> = sqlx::query_scalar(
            "SELECT shobj_description(oid, 'pg_database') FROM pg_database WHERE datname = $1",
        )
        .bind(super::template_name(&mut conn).await?)
        .fetch_one(&mut conn)
        .await?;
        conn.close().await?;
        assert_eq!(template.as_deref(), Some(TEMPLATE_DONE));
        Ok(())
    }

    /// Whether a database of this name exists.
    async fn exists(conn: &mut PgConnection, name: &str) -> Result<bool, sqlx::Error> {
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM pg_database WHERE datname = $1)")
            .bind(name)
            .fetch_one(conn)
            .await
    }

    /// A test database is dropped once its `TestDb` has ended (its lock session is gone), never while it is alive;
    /// an unmarked one of an older harness is kept until it is old enough.
    #[tokio::test]
    async fn an_ended_test_database_is_dropped_and_a_live_one_kept()
    -> Result<(), Box<dyn std::error::Error>> {
        let live = super::TestDb::new().await?;
        let ended = super::TestDb::empty().await?;
        let ended_name = ended.name.clone();
        let mut conn = live.connect_admin().await?;
        // The harness's lock is per database (the `postgres` one), and every reap runs under it, as in `make`.
        let mut locked =
            PgConnection::connect_with(&live.admin_options().database("postgres")).await?;
        locked.execute(super::HARNESS_LOCK).await?;
        // Named to sort first among the unmarked, so the batches reach it before a cluster's older leftovers.
        let unmarked = format!(
            "krishiv_test_00000000{}",
            &Uuid::new_v4().simple().to_string()[8..]
        );
        conn.execute(sqlx::AssertSqlSafe(format!("CREATE DATABASE {unmarked}")))
            .await?;
        ended._roles.close().await?;
        drop(ended.store);
        // The backend leaves pg_stat_activity a moment after its client closes.
        for _ in 0..100 {
            let named: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM pg_stat_activity WHERE application_name = $1)",
            )
            .bind(&ended_name)
            .fetch_one(&mut conn)
            .await?;
            if !named {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        // Other tests leave ended databases too: drop batches until this one is gone (or nothing is left to drop).
        for _ in 0..1000 {
            super::reap_ended(&mut locked, super::REAP_BATCH, super::UNMARKED_AGE).await?;
            if !exists(&mut conn, &ended_name).await? {
                break;
            }
        }
        assert!(
            !exists(&mut conn, &ended_name).await?,
            "{ended_name} is left"
        );
        assert!(
            exists(&mut conn, &live.name).await?,
            "the live database was dropped"
        );
        assert!(
            exists(&mut conn, &unmarked).await?,
            "a young unmarked database was dropped"
        );
        // Old enough (any age), with nobody connected, the unmarked one goes too.
        for _ in 0..1000 {
            super::reap_ended(&mut locked, super::REAP_BATCH, "0 seconds").await?;
            if !exists(&mut conn, &unmarked).await? {
                break;
            }
        }
        assert!(!exists(&mut conn, &unmarked).await?, "{unmarked} is left");
        assert!(
            exists(&mut conn, &live.name).await?,
            "the live database was dropped"
        );
        locked.close().await?;
        conn.close().await?;
        Ok(())
    }

    #[tokio::test]
    async fn a_template_left_half_made_is_made_again() -> Result<(), Box<dyn std::error::Error>> {
        let url = std::env::var(DATABASE_URL_VAR).map_err(|_| TestkitError::NoDatabase)?;
        let admin: PgConnectOptions = url.parse()?;
        let mut conn = PgConnection::connect_with(&admin.clone().database("postgres")).await?;
        // The roles first, as every harness run does, and under its lock as every run does.
        conn.execute(super::HARNESS_LOCK).await?;
        super::bootstrap(&mut conn).await?;
        // A run that died after `CREATE DATABASE` and before its migrations finished: an empty database.
        let name = format!("krishiv_tmpl_cut_{}", Uuid::new_v4().simple());
        conn.execute(sqlx::AssertSqlSafe(format!("CREATE DATABASE {name}")))
            .await?;
        let ready = template_ready(&mut conn, &admin, &name).await;
        conn.execute(super::HARNESS_UNLOCK).await?;
        ready?;
        let comment: Option<String> = sqlx::query_scalar(
            "SELECT shobj_description(oid, 'pg_database') FROM pg_database WHERE datname = $1",
        )
        .bind(&name)
        .fetch_one(&mut conn)
        .await?;
        let mut made = PgConnection::connect_with(&admin.clone().database(&name)).await?;
        let migrated: bool =
            sqlx::query_scalar("SELECT to_regclass('public.schema_compat') IS NOT NULL")
                .fetch_one(&mut made)
                .await?;
        made.close().await?;
        conn.execute(sqlx::AssertSqlSafe(format!(
            "DROP DATABASE {name} WITH (FORCE)"
        )))
        .await?;
        conn.close().await?;
        assert_eq!(comment.as_deref(), Some(TEMPLATE_DONE));
        assert!(migrated, "the half-made template was reused");
        Ok(())
    }
}
