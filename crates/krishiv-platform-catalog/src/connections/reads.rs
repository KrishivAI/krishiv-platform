// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What an engine reads a table of a foreign catalog with: the database's address, its user and the password, for one
//! session ([`Reads::grant`]), and the end of that session ([`Reads::finish`]).
//!
//! **A grant is a task.** Its row in `connection_tasks` is claimed from the start, so it counts against the
//! connection's `read.max_sessions` beside the tests and the listings. Its place is free when the engine tells the end,
//! or [`tasks::KEPT`] after [`GRANTED`] when nobody does.
//!
//! **Who may ask again.** The engine chooses the grant's id. The same principal on the same member, in the same
//! statement and for the same table, gets the same grant again while it is open: an answer may be lost on its way. For
//! anybody else the id is not there.
//!
//! **The password** is opened after the record of its release is committed, and it is in the answer's body only: in no
//! row, record, error or log line. Who may read the table is decided by the caller ([`crate::api::browse`]).

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use axum::http::header::{CACHE_CONTROL, CONTENT_TYPE};
use axum::response::{IntoResponse, Response};
use krishiv_platform_api::audited::{Changed, record_for};
use krishiv_platform_store::Store;
use krishiv_platform_types::{ApiError, CatalogId, ComputeId, ConnectionId, ErrorCode, PlatformId};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::{PgConnection, Row};
use uuid::Uuid;
use zeroize::Zeroizing;

use super::binding::BindingKind;
use super::check::{Manifest, Options};
use super::external::{ConnectionSecrets, NoValue, RELEASED, STATEMENT_TIMEOUT as TIMEOUT};
use super::foreign::ForeignOptions;
use super::routes::{changed, object};
use super::tasks::{self, Kind, Place};
use super::verdict::is_sqlstate;
use super::{db_failed, internal, store};
use crate::context::store::Tenant;

/// How long an engine has for one session.
pub const GRANTED: Duration = Duration::from_secs(300);

/// After how many seconds an engine asks again when every session is taken.
pub const ASK_AGAIN: u32 = 2;

/// The limit of a read beside its time. A catalog may set each one lower than its connection does, and not higher.
const ROWS: &str = "read.max_estimated_rows";

/// Why a read failed, in the engine's words.
const REASONS: [&str; 11] = [
    "dns_failed",
    "tcp_refused",
    "tcp_timeout",
    "egress_refused",
    "tls_failed",
    "tls_name_mismatch",
    "auth_failed",
    "auth_method_refused",
    "database_missing",
    "permission_denied",
    "server_error",
];

/// Who reads: the engine's member, and what it runs when its token says so.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Reader {
    /// The member whose token the call came with.
    pub member: Uuid,
    /// The statement the token is for. A member's own token names none.
    pub statement: Option<Uuid>,
    /// The token's workspace.
    pub workspace: Uuid,
}

/// The table one session reads, which the caller may read.
#[derive(Debug)]
pub(crate) struct Wanted<'a> {
    pub(crate) read: Uuid,
    pub(crate) principal: Uuid,
    pub(crate) catalog: Uuid,
    /// What the catalog was when the caller's rights were checked.
    pub(crate) connection: Uuid,
    pub(crate) options: &'a ForeignOptions,
    pub(crate) schema: &'a str,
    pub(crate) table: &'a str,
}

/// Why there is no grant.
#[derive(Debug)]
pub(crate) enum NoGrant {
    /// Every session of the connection is taken.
    Busy,
    Failed(ApiError),
}

impl From<ApiError> for NoGrant {
    fn from(error: ApiError) -> Self {
        Self::Failed(error)
    }
}

impl From<sqlx::Error> for NoGrant {
    fn from(error: sqlx::Error) -> Self {
        Self::Failed(db_failed(error))
    }
}

/// How a session ended.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Finished {
    Done,
    Failed {
        reason: String,
        #[serde(default)]
        sqlstate: Option<String>,
    },
}

impl Finished {
    /// What the grant's row keeps: the reason, and the SQLSTATE after a colon. `Err` names the field that is wrong.
    fn failure(&self) -> Result<Option<String>, ApiError> {
        let Self::Failed { reason, sqlstate } = self else {
            return Ok(None);
        };
        if !REASONS.contains(&reason.as_str()) {
            return Err(super::field(
                "reason",
                "is not a reason that this release knows",
            ));
        }
        match sqlstate {
            None => Ok(Some(reason.clone())),
            Some(state) if is_sqlstate(state) => Ok(Some(format!("{reason}:{state}"))),
            Some(_) => Err(super::field("sqlstate", "is not a SQLSTATE")),
        }
    }
}

/// An open grant, as its row has it.
struct Grant {
    at: Place,
    connection: Uuid,
    options: Options,
    secret: Uuid,
    secret_version: i64,
}

#[derive(Serialize)]
struct Target<'a> {
    host: &'a str,
    port: u16,
    database: &'a str,
    user: &'a str,
    password: &'a str,
    tls: &'a str,
}

#[derive(Serialize)]
struct Limits {
    statement_timeout_seconds: u64,
    max_estimated_rows: u64,
}

#[derive(Serialize)]
struct Answer<'a> {
    read_id: Uuid,
    schema: &'a str,
    table: &'a str,
    target: Target<'a>,
    limits: Limits,
    expires_in_seconds: u64,
}

impl Answer<'_> {
    /// The body, in memory that is overwritten when it is dropped. It never grows: that would leave a copy behind.
    fn body(&self) -> Option<Zeroizing<Vec<u8>>> {
        let target = &self.target;
        let texts = [
            self.schema,
            self.table,
            target.host,
            target.database,
            target.user,
            target.password,
            target.tls,
        ];
        // JSON writes a byte as six at most.
        let room = texts
            .iter()
            .map(|t| t.len())
            .sum::<usize>()
            .checked_mul(6)?;
        let mut body = Zeroizing::new(Vec::with_capacity(room.checked_add(512)?));
        serde_json::to_writer(&mut *body, self).ok()?;
        Some(body)
    }
}

/// The body of a grant.
pub(crate) struct Granted(Zeroizing<Vec<u8>>);

impl fmt::Debug for Granted {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Granted").finish_non_exhaustive()
    }
}

impl IntoResponse for Granted {
    fn into_response(self) -> Response {
        let headers = [
            (CONTENT_TYPE, "application/json"),
            (CACHE_CONTROL, "no-store"),
        ];
        (headers, axum::body::Bytes::from_owner(self.0)).into_response()
    }
}

/// The body for `grant` with the open password; `None` when an option or the password cannot be sent.
fn body_of(
    grant: &Grant,
    schema: &str,
    table: &str,
    password: &[u8],
    left: u64,
) -> Option<Zeroizing<Vec<u8>>> {
    let text = |name: &str| grant.options.get(name)?.as_str();
    let number = |name: &str| grant.options.get(name)?.as_u64();
    Answer {
        read_id: grant.at.id,
        schema,
        table,
        target: Target {
            host: text("host")?,
            port: u16::try_from(number("port")?).ok()?,
            database: text("database")?,
            user: text("user")?,
            password: std::str::from_utf8(password).ok()?,
            tls: text("tls")?,
        },
        limits: Limits {
            statement_timeout_seconds: number(TIMEOUT)?,
            max_estimated_rows: number(ROWS)?,
        },
        expires_in_seconds: left,
    }
    .body()
}

/// Sets each limit in `options` to the catalog's when that one is stricter.
fn narrow(options: &mut Options, foreign: &ForeignOptions) -> Result<(), ApiError> {
    for name in [TIMEOUT, ROWS] {
        let Some(text) = foreign.settings.get(name) else {
            continue;
        };
        let own: u64 = text
            .parse()
            .map_err(|_| internal("a foreign catalog's limit is not a number".into()))?;
        let connection = options.get(name).and_then(Value::as_u64);
        options.insert(
            name.to_owned(),
            connection.map_or(own, |c| c.min(own)).into(),
        );
    }
    Ok(())
}

fn gone(message: &str) -> ApiError {
    ApiError::new(ErrorCode::Conflict, message)
        .with_class(tasks::CHANGED, None)
        .with_hint("Run the query again.")
}

const MOVED: &str = "The catalog or its connection changed while the query started.";

/// The grants of the reads of foreign catalogs.
#[derive(Clone)]
pub struct Reads {
    store: Store,
    secrets: Arc<dyn ConnectionSecrets>,
}

impl fmt::Debug for Reads {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Reads").finish_non_exhaustive()
    }
}

impl Reads {
    /// The grants in `store`, with the passwords that `secrets` opens.
    #[must_use]
    pub fn new(store: Store, secrets: Arc<dyn ConnectionSecrets>) -> Self {
        Self { store, secrets }
    }

    /// Gives `reader` one session to read `wanted` with. The caller has checked that the principal may read it.
    pub(crate) async fn grant(
        &self,
        tenant: Tenant,
        reader: Reader,
        wanted: &Wanted<'_>,
    ) -> Result<Granted, NoGrant> {
        let grant = self.take(tenant, reader, wanted).await?;
        let Grant {
            at,
            secret,
            secret_version,
            ..
        } = grant;
        // The release is on record by now.
        let opened = self
            .secrets
            .open(tenant.org_id, tenant.workspace_id, secret, secret_version)
            .await;
        let password = match opened {
            Ok(value) => value,
            Err(why) => {
                let (word, error) = match why {
                    NoValue::Gone => ("changed", gone(MOVED)),
                    NoValue::Unavailable(why) => (
                        "secret_unavailable",
                        ApiError::new(
                            ErrorCode::Unavailable,
                            "The connection's secret cannot be opened now.",
                        )
                        .with_class(tasks::SECRET_UNAVAILABLE, None)
                        .with_cause(why),
                    ),
                };
                self.give_up(at, word).await?;
                return Err(error.into());
            }
        };
        // Opening took time: the grant may be over, or its connection or workspace gone, and then the password goes
        // nowhere.
        let mut tx = tasks::begin(&self.store, tenant).await?;
        let there = tasks::there(&mut tx, tenant, grant.connection).await?;
        let left: Option<i64> = sqlx::query_scalar(
            "UPDATE connection_tasks SET opened_at = coalesce(opened_at, clock_timestamp()) \
             WHERE org_id = $1 AND workspace_id = $2 AND id = $3 AND state = 'claimed' \
             AND deadline > clock_timestamp() + interval '1 second' \
             RETURNING floor(extract(epoch FROM deadline - clock_timestamp()))::bigint",
        )
        .bind(tenant.org_id)
        .bind(tenant.workspace_id)
        .bind(at.id)
        .fetch_optional(&mut *tx)
        .await?;
        let left = left.and_then(|left| u64::try_from(left).ok());
        let Some(left) = left.filter(|_| there) else {
            tasks::close(&mut tx, at, "done", Some("changed")).await?;
            tasks::commit(tx).await?;
            return Err(gone(MOVED).into());
        };
        tasks::commit(tx).await?;
        match body_of(&grant, wanted.schema, wanted.table, &password, left) {
            Some(body) => Ok(Granted(body)),
            None => {
                self.give_up(at, "secret_unavailable").await?;
                Err(
                    internal("a connection has an option or a secret that cannot be sent".into())
                        .into(),
                )
            }
        }
    }

    /// Makes the grant's row, or finds the one that the same reader has, and records that its password is released.
    async fn take(
        &self,
        tenant: Tenant,
        reader: Reader,
        wanted: &Wanted<'_>,
    ) -> Result<Grant, NoGrant> {
        let mut tx = tasks::begin(&self.store, tenant).await?;
        // Every grant, test and listing of the connection counts under this lock.
        let row = store::lock(&mut tx, tenant, wanted.connection)
            .await?
            .ok_or_else(|| gone(MOVED))?;
        if !unchanged(&mut tx, tenant, wanted).await? {
            return Err(gone(MOVED).into());
        }
        let manifest = Manifest::of(&row.kind)
            .ok_or_else(|| internal("a connection has a kind without a manifest".into()))?;
        let (grant, slot) = if let Some(found) = open_grant(&mut tx, tenant, reader, wanted).await?
        {
            found
        } else {
            if tasks::busy(
                &mut tx,
                tenant,
                row.id,
                Kind::READ,
                tasks::sessions(&row.options),
            )
            .await?
            {
                return Err(NoGrant::Busy);
            }
            let slots = manifest.secrets.iter();
            let (slot, secret) = slots
                .filter(|slot| BindingKind::Statement.may_have(slot))
                .find_map(|slot| Some((slot.name, *row.secret_refs.get(slot.name)?)))
                .ok_or_else(|| gone("The connection has no password to read with."))?;
            let secret_version = store::secret_version(&mut tx, tenant, secret)
                .await?
                .ok_or_else(|| gone("The secret of the connection is gone."))?;
            let mut options = manifest.answered(&row.options, true);
            options.insert(
                "database".to_owned(),
                wanted.options.database.as_str().into(),
            );
            narrow(&mut options, wanted.options)?;
            let grant = Grant {
                at: Place {
                    tenant,
                    id: wanted.read,
                },
                connection: row.id,
                options,
                secret,
                secret_version,
            };
            if !insert(&mut tx, reader, wanted, &grant, slot, row.version).await? {
                // The id is another task's.
                return Err(ApiError::not_found().into());
            }
            (grant, slot.to_owned())
        };
        let compute: Option<Uuid> = sqlx::query_scalar(
            "SELECT compute_id FROM compute_members WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
        )
        .bind(tenant.org_id)
        .bind(tenant.workspace_id)
        .bind(reader.member)
        .fetch_optional(&mut *tx)
        .await?;
        let compute = compute.map(|id| ComputeId::from_uuid(id).to_string());
        let connection = ConnectionId::from_uuid(row.id).to_string();
        let catalog = CatalogId::from_uuid(wanted.catalog).to_string();
        let read = wanted.read.to_string();
        let (secret, version) = (grant.secret.to_string(), grant.secret_version.to_string());
        let on = Changed {
            details: &[
                ("catalog", &catalog),
                ("schema", wanted.schema),
                ("table", wanted.table),
                ("read", &read),
                ("slot", &slot),
                ("secret", &secret),
                ("secret_version", &version),
            ],
            compute_id: compute.as_deref(),
            ..changed(object(Some(&connection), Some(&row.name)), &[])
        };
        record_for(&mut tx, wanted.principal, RELEASED, &on).await?;
        tasks::commit(tx).await?;
        Ok(grant)
    }

    async fn give_up(&self, at: Place, why: &str) -> Result<(), ApiError> {
        let mut tx = tasks::begin(&self.store, at.tenant).await?;
        tasks::close(&mut tx, at, "done", Some(why))
            .await
            .map_err(db_failed)?;
        tasks::commit(tx).await
    }

    /// Ends the session `read` of the principal on the reader's member, which frees its place. A session that ended
    /// before stays as it ended. It asks for no open statement: a query that was cancelled still tells its ends.
    pub(crate) async fn finish(
        &self,
        tenant: Tenant,
        reader: Reader,
        principal: Uuid,
        catalog: Uuid,
        read: Uuid,
        how: &Finished,
    ) -> Result<(), ApiError> {
        let failure = how.failure()?;
        let mut tx = tasks::begin(&self.store, tenant).await?;
        let own: Option<bool> = sqlx::query_scalar(
            "SELECT true FROM connection_tasks WHERE org_id = $1 AND workspace_id = $2 AND id = $3 \
             AND kind = 'read' AND member_id = $4 AND created_by = $5 AND catalog_id = $6 \
             AND statement_id IS NOT DISTINCT FROM $7 FOR UPDATE",
        )
        .bind(tenant.org_id)
        .bind(tenant.workspace_id)
        .bind(read)
        .bind(reader.member)
        .bind(principal)
        .bind(catalog)
        .bind(reader.statement)
        .fetch_optional(&mut *tx)
        .await
        .map_err(db_failed)?;
        own.ok_or_else(ApiError::not_found)?;
        let at = Place { tenant, id: read };
        tasks::close(&mut tx, at, "done", failure.as_deref())
            .await
            .map_err(db_failed)?;
        tasks::commit(tx).await
    }
}

/// Whether the catalog is still what it was when the caller's rights were checked.
async fn unchanged(
    conn: &mut PgConnection,
    tenant: Tenant,
    wanted: &Wanted<'_>,
) -> Result<bool, NoGrant> {
    let now: Option<(Uuid, String)> = sqlx::query_as(
        "SELECT connection_id, options::text FROM catalogs WHERE org_id = $1 AND workspace_id = $2 AND id = $3 \
         AND kind = 'foreign' AND deleted_at IS NULL",
    )
    .bind(tenant.org_id)
    .bind(tenant.workspace_id)
    .bind(wanted.catalog)
    .fetch_optional(&mut *conn)
    .await?;
    let Some((connection, options)) = now else {
        return Ok(false);
    };
    let options: ForeignOptions = serde_json::from_str(&options)
        .map_err(|_| internal("a foreign catalog's options do not read".into()))?;
    Ok(connection == wanted.connection && options == *wanted.options)
}

/// The open grant of the same reader for the same table, and the slot of its secret. An id that is somebody else's, or
/// whose session is over, is not there.
async fn open_grant(
    conn: &mut PgConnection,
    tenant: Tenant,
    reader: Reader,
    wanted: &Wanted<'_>,
) -> Result<Option<(Grant, String)>, NoGrant> {
    let row = sqlx::query(
        "SELECT options::text AS options, slot, secret_id, secret_version, \
                coalesce(kind = 'read' AND state = 'claimed' AND deadline > clock_timestamp() \
                    AND member_id = $4 AND statement_id IS NOT DISTINCT FROM $5 AND created_by = $6 \
                    AND catalog_id = $7 AND connection_id = $8 AND schema_name = $9 AND table_name = $10, false) \
                    AS own \
         FROM connection_tasks WHERE org_id = $1 AND workspace_id = $2 AND id = $3 FOR UPDATE",
    )
    .bind(tenant.org_id)
    .bind(tenant.workspace_id)
    .bind(wanted.read)
    .bind(reader.member)
    .bind(reader.statement)
    .bind(wanted.principal)
    .bind(wanted.catalog)
    .bind(wanted.connection)
    .bind(wanted.schema)
    .bind(wanted.table)
    .fetch_optional(&mut *conn)
    .await?;
    let Some(row) = row else { return Ok(None) };
    if !row.try_get::<bool, _>("own")? {
        return Err(ApiError::not_found().into());
    }
    let options = serde_json::from_str(row.try_get("options")?)
        .map_err(|_| internal("a grant's options do not read".into()))?;
    let grant = Grant {
        at: Place {
            tenant,
            id: wanted.read,
        },
        connection: wanted.connection,
        options,
        secret: row.try_get("secret_id")?,
        secret_version: row.try_get("secret_version")?,
    };
    Ok(Some((grant, row.try_get("slot")?)))
}

/// Writes the row of a new grant; `false` when its id is taken. Its time begins now, not with the transaction, which
/// may have waited for the connection.
async fn insert(
    conn: &mut PgConnection,
    reader: Reader,
    wanted: &Wanted<'_>,
    grant: &Grant,
    slot: &str,
    connection_version: i64,
) -> Result<bool, sqlx::Error> {
    let options =
        serde_json::to_string(&grant.options).map_err(|e| sqlx::Error::Encode(Box::new(e)))?;
    let Place { tenant, id } = grant.at;
    let made = sqlx::query(
        "INSERT INTO connection_tasks (org_id, workspace_id, id, connection_id, kind, options, slot, secret_id, \
         secret_version, connection_version, created_by, catalog_id, member_id, statement_id, schema_name, \
         table_name, claimed_by, state, created_at, claimed_at, released_at, deadline) \
         SELECT $1, $2, $3, $4, $5, $6::text::jsonb, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, \
                'claimed', c.now, c.now, c.now, c.now + make_interval(secs => $18) \
         FROM (SELECT clock_timestamp() AS now) c ON CONFLICT (org_id, workspace_id, id) DO NOTHING",
    )
    .bind(tenant.org_id)
    .bind(tenant.workspace_id)
    .bind(id)
    .bind(grant.connection)
    .bind(Kind::READ)
    .bind(options)
    .bind(slot)
    .bind(grant.secret)
    .bind(grant.secret_version)
    .bind(connection_version)
    .bind(wanted.principal)
    .bind(wanted.catalog)
    .bind(reader.member)
    .bind(reader.statement)
    .bind(wanted.schema)
    .bind(wanted.table)
    .bind(format!("member:{}", reader.member))
    .bind(tasks::seconds(GRANTED))
    .execute(&mut *conn)
    .await?;
    Ok(made.rows_affected() == 1)
}

#[cfg(test)]
mod tests {
    #![expect(clippy::unwrap_used, clippy::panic, reason = "tests")]

    use serde_json::json;

    use super::*;

    fn grant(options: Value) -> Grant {
        let Value::Object(options) = options else {
            panic!("options are an object")
        };
        Grant {
            at: Place {
                tenant: Tenant {
                    org_id: Uuid::nil(),
                    workspace_id: Uuid::nil(),
                },
                id: Uuid::nil(),
            },
            connection: Uuid::nil(),
            options,
            secret: Uuid::nil(),
            secret_version: 1,
        }
    }

    fn all() -> Value {
        json!({
            "host": "db.example.com", "port": 5432, "database": "shop", "user": "reader", "tls": "verify-full",
            TIMEOUT: 300, ROWS: 1000,
        })
    }

    #[test]
    fn the_body_holds_what_the_engine_reads_and_never_grows() {
        let password = "\u{1}\"ü".repeat(200);
        let body = body_of(
            &grant(all()),
            "public",
            "or\"ders",
            password.as_bytes(),
            299,
        )
        .unwrap();
        let read: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(
            read,
            json!({
                "read_id": Uuid::nil(), "schema": "public", "table": "or\"ders",
                "target": {
                    "host": "db.example.com", "port": 5432, "database": "shop", "user": "reader",
                    "password": password, "tls": "verify-full",
                },
                "limits": {"statement_timeout_seconds": 300, "max_estimated_rows": 1000},
                "expires_in_seconds": 299,
            })
        );
        let texts = [
            "public",
            "or\"ders",
            "db.example.com",
            "shop",
            "reader",
            "verify-full",
        ];
        let room = (texts.iter().map(|t| t.len()).sum::<usize>() + password.len()) * 6 + 512;
        assert!(body.len() <= room, "{} > {room}", body.len());
    }

    #[test]
    fn a_grant_shows_no_password() {
        let body = body_of(&grant(all()), "public", "orders", b"s3cret", 1).unwrap();
        assert_eq!(format!("{:?}", Granted(body)), "Granted { .. }");
    }

    #[test]
    fn what_cannot_be_sent_has_no_body() {
        assert!(body_of(&grant(all()), "s", "t", &[0xff], 1).is_none());
        let mut port = all();
        port["port"] = json!(70_000);
        assert!(body_of(&grant(port), "s", "t", b"p", 1).is_none());
    }

    #[test]
    fn a_catalog_narrows_a_limit_and_never_widens_it() {
        for (own, wanted) in [("60", 60), ("300", 300), ("9000", 300)] {
            let mut options = grant(all()).options;
            let foreign = ForeignOptions {
                settings: [(TIMEOUT.to_owned(), own.to_owned())].into(),
                ..ForeignOptions::default()
            };
            narrow(&mut options, &foreign).unwrap();
            assert_eq!(options[TIMEOUT], json!(wanted), "{own}");
            assert_eq!(options[ROWS], json!(1000), "{own}");
        }
    }

    #[test]
    fn an_end_is_done_or_one_of_the_known_reasons() {
        let read = |text: &str| serde_json::from_str::<Finished>(text);
        assert_eq!(
            read(r#"{"outcome":"done"}"#).unwrap().failure().unwrap(),
            None
        );
        for reason in REASONS {
            let end = Finished::Failed {
                reason: reason.to_owned(),
                sqlstate: Some("42501".to_owned()),
            };
            assert_eq!(end.failure().unwrap(), Some(format!("{reason}:42501")));
        }
        let end = read(r#"{"outcome":"failed","reason":"tcp_timeout","sqlstate":null}"#).unwrap();
        assert_eq!(end.failure().unwrap().as_deref(), Some("tcp_timeout"));
        for (reason, state) in [("password=x", None), ("auth_failed", Some("no state"))] {
            let end = Finished::Failed {
                reason: reason.to_owned(),
                sqlstate: state.map(str::to_owned),
            };
            assert!(end.failure().is_err(), "{reason}");
        }
        assert!(read(r#"{"outcome":"gone"}"#).is_err());
    }
}
