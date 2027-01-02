// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The rows of the tasks that the data plane does for connections (`connection_tasks`): a test or a listing waits
//! [`QUEUED`], one instance of the data plane claims it, and from then on it has [`RUNS`]. Every time is the
//! database's. A test has an operation; a listing has none, and its row says how it failed.
//!
//! A read is a task too, but no instance of the data plane takes it: an engine has it from the start
//! ([`reads`](super::reads)). It counts and expires as the others do.
//!
//! One connection has at most [`TESTS`] claimed tests and [`LISTINGS`] claimed listings, and together no more than its
//! `read.max_sessions`: the claim locks the connection's row first. A place is free again when the instance reported
//! the end, or [`KEPT`] after the deadline, by when the instance has dropped its session.

use std::time::Duration;

use krishiv_platform_api::audited::record_operation_end;
use krishiv_platform_api::housekeeping::OPERATION_KEPT;
use krishiv_platform_api::new_support_id;
use krishiv_platform_api::operation::{self, Outcome, Scope};
use krishiv_platform_store::queue::housekeeping::{BoxFuture, Step, Work};
use krishiv_platform_store::{CrossOrgTx, Store, StoreError, TenantTx};
use krishiv_platform_types::{ApiError, ErrorCode, OperationId, PlatformId};
use serde_json::{Value, json};
use sqlx::postgres::PgRow;
use sqlx::{PgConnection, Row};
use tokio::time::Instant;
use uuid::Uuid;

use super::check::Options;
use super::rotation::{self, Settled, Tried};
use super::{db_failed, store};
use crate::context::store::Tenant;

/// The kind of the operation of a test.
pub const TEST: &str = "connection.test";

/// The kind of the operation of a rotation: a test with a password that is kept only when it passes.
pub const ROTATE: &str = "connection.rotate";

/// How long a task waits for an instance of the data plane.
pub const QUEUED: Duration = Duration::from_secs(10);

/// How long a claimed task may run.
pub const RUNS: Duration = Duration::from_secs(30);

/// How long after its deadline a task keeps its connection's place.
pub const KEPT: Duration = Duration::from_secs(10);

/// The tests of one connection that may run at once.
pub const TESTS: i64 = 1;

/// The listings of one connection that may run at once.
pub const LISTINGS: i64 = 2;

/// The sessions of a connection that does not set `read.max_sessions`.
const SESSIONS: i64 = 4;

/// The class of a task that no instance of the data plane claimed.
pub const NO_WORKER: &str = "KRISHIV_CONNECTION_NO_WORKER";

/// The class of a task that waited for another one of its connection until its own time was up.
pub const BUSY: &str = "KRISHIV_CONNECTION_BUSY";

/// The class of a task whose instance did not report its end.
pub const LOST: &str = "KRISHIV_CONNECTION_TEST_LOST";

/// The class of a task whose connection was deleted, or whose secret is not the one it was made for any more. An
/// edit of the connection ends no test, which runs with the options it was asked for; it fails a rotation.
pub const CHANGED: &str = "KRISHIV_CONNECTION_CHANGED";

/// The class of a task whose secret could not be opened.
pub const SECRET_UNAVAILABLE: &str = "KRISHIV_CONNECTION_SECRET_UNAVAILABLE";

/// The waiting tasks that one look for a claim reads.
const LOOKED_AT: i64 = 16;

/// The rows that one step of the housekeeping reads.
const BATCH: i64 = 100;

pub(super) fn seconds(time: Duration) -> f64 {
    time.as_secs_f64()
}

/// What a task does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    /// It tests the connection, and its id is its operation's.
    Test,
    /// It lists what a foreign catalog's database holds, under one of the catalog's generations.
    Listing { catalog: Uuid, generation: i64 },
}

impl Kind {
    /// The column's word for a test.
    pub(super) const TEST: &'static str = "test";
    /// The column's word for a listing.
    pub(super) const LISTING: &'static str = "listing";
    /// The column's word for a read.
    pub(super) const READ: &'static str = "read";
}

/// The sessions that a connection with these options may have.
pub(super) fn sessions(options: &Options) -> i64 {
    options
        .get("read.max_sessions")
        .and_then(Value::as_i64)
        .unwrap_or(SESSIONS)
}

/// A task, as it is made.
#[derive(Debug)]
pub(super) struct NewTask<'a> {
    pub(super) kind: Kind,
    pub(super) id: Uuid,
    pub(super) connection: Uuid,
    pub(super) connection_version: i64,
    pub(super) options: &'a Options,
    pub(super) slot: &'a str,
    pub(super) secret: Uuid,
    pub(super) secret_version: i64,
    /// Whether the version waits to become the secret's current one.
    pub(super) rotates: bool,
    pub(super) by: Uuid,
}

/// Makes a waiting task, unless it is a listing that is open already. Its time begins now, not with the transaction,
/// which may have waited for a lock.
pub(super) async fn insert(
    conn: &mut PgConnection,
    tenant: Tenant,
    task: &NewTask<'_>,
) -> Result<(), sqlx::Error> {
    let options =
        serde_json::to_string(task.options).map_err(|e| sqlx::Error::Encode(Box::new(e)))?;
    let (kind, catalog, generation) = match task.kind {
        Kind::Test => (Kind::TEST, None, None),
        Kind::Listing {
            catalog,
            generation,
        } => (Kind::LISTING, Some(catalog), Some(generation)),
    };
    sqlx::query(
        "INSERT INTO connection_tasks (org_id, workspace_id, id, connection_id, kind, options, slot, secret_id, \
         secret_version, connection_version, created_at, deadline, created_by, catalog_id, generation, rotates) \
         SELECT $1, $2, $3, $4, $12, $5::text::jsonb, $6, $7, $8, $9, c.now, c.now + make_interval(secs => $10), \
                $11, $13, $14, $15 FROM (SELECT clock_timestamp() AS now) c \
         ON CONFLICT (org_id, workspace_id, catalog_id, generation) \
             WHERE kind = 'listing' AND state IN ('queued', 'claimed') DO NOTHING",
    )
    .bind(tenant.org_id)
    .bind(tenant.workspace_id)
    .bind(task.id)
    .bind(task.connection)
    .bind(options)
    .bind(task.slot)
    .bind(task.secret)
    .bind(task.secret_version)
    .bind(task.connection_version)
    .bind(seconds(QUEUED))
    .bind(task.by)
    .bind(kind)
    .bind(catalog)
    .bind(generation)
    .bind(task.rotates)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// Holds off every other new task of this kind in the workspace until the transaction ends, so that the counts stay
/// true.
pub(super) async fn count_alone(
    conn: &mut PgConnection,
    tenant: Tenant,
    kind: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "SELECT pg_advisory_xact_lock(hashtextextended('connection_' || $2 || 's:' || $1::uuid::text, 0))",
    )
    .bind(tenant.workspace_id)
    .bind(kind)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// After how many seconds the connection may have another waiting task of this kind; `None` when it may have one
/// now.
pub(super) async fn full_queue(
    conn: &mut PgConnection,
    tenant: Tenant,
    connection: Uuid,
    kind: &str,
    most: i64,
) -> Result<Option<u32>, sqlx::Error> {
    let after: Option<i64> = sqlx::query_scalar(
        "SELECT greatest(1, ceil(extract(epoch FROM min(deadline) - clock_timestamp())))::bigint \
         FROM connection_tasks WHERE org_id = $1 AND workspace_id = $2 AND connection_id = $3 \
         AND kind = $5 AND state = 'queued' AND deadline > clock_timestamp() HAVING count(*) >= $4",
    )
    .bind(tenant.org_id)
    .bind(tenant.workspace_id)
    .bind(connection)
    .bind(most)
    .bind(kind)
    .fetch_optional(&mut *conn)
    .await?;
    Ok(after.map(|s| u32::try_from(s).unwrap_or(1)))
}

/// After how many seconds the workspace may begin another task of this kind; `None` when it may now.
pub(super) async fn full_minute(
    conn: &mut PgConnection,
    tenant: Tenant,
    kind: &str,
    most: i64,
) -> Result<Option<u32>, sqlx::Error> {
    // The one that has to leave the minute is the oldest of the last `most`.
    let after: Option<i64> = sqlx::query_scalar(
        "SELECT greatest(1, ceil(extract(epoch FROM created_at + interval '1 minute' - clock_timestamp())))::bigint \
         FROM connection_tasks WHERE org_id = $1 AND workspace_id = $2 AND kind = $4 \
         AND created_at > clock_timestamp() - interval '1 minute' ORDER BY created_at DESC OFFSET $3 LIMIT 1",
    )
    .bind(tenant.org_id)
    .bind(tenant.workspace_id)
    .bind(most.saturating_sub(1))
    .bind(kind)
    .fetch_optional(&mut *conn)
    .await?;
    Ok(after.map(|s| u32::try_from(s).unwrap_or(1)))
}

/// A task somewhere in the install.
#[derive(Debug, Clone, Copy)]
pub(super) struct Place {
    pub(super) tenant: Tenant,
    pub(super) id: Uuid,
}

fn place(row: &sqlx::postgres::PgRow) -> Result<Place, sqlx::Error> {
    Ok(Place {
        tenant: Tenant {
            org_id: row.try_get("org_id")?,
            workspace_id: row.try_get("workspace_id")?,
        },
        id: row.try_get("id")?,
    })
}

/// Whether the install has one organization at most. The password of one must not go to a process that also works for
/// another, and nothing tells yet which organization an instance works for.
pub(super) async fn one_organization(tx: &mut CrossOrgTx) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar("SELECT count(*) <= 1 FROM organizations WHERE deleted_at IS NULL")
        .fetch_one(&mut **tx)
        .await
}

/// Lets no other organization come before the transaction ends (the migration's `organizations_come_alone` waits for
/// it). It waits for one that is coming, so what [`one_organization`] answers next is true until the commit.
pub(super) async fn no_organization_comes(conn: &mut PgConnection) -> Result<(), sqlx::Error> {
    sqlx::query("SELECT pg_advisory_xact_lock_shared(hashtextextended('organizations_live', 0))")
        .execute(&mut *conn)
        .await?;
    Ok(())
}

/// Keeps the hand-over of the task `id` and the report of its end apart, until the transaction ends: whoever comes
/// second waits. Taken before every lock on a row, in a transaction that outlives the one that marks the value as open.
///
/// The transaction asks for what it needs, whatever the database's defaults are. What it reads after a wait is what is
/// committed then. It may be idle until the task's deadline is long past, so a session that is ended for that frees no
/// task that can still be reported.
pub(super) async fn alone(store: &Store, id: Uuid) -> Result<CrossOrgTx, StoreError> {
    let mut tx = store.cross_organization().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL READ COMMITTED")
        .execute(&mut *tx)
        .await?;
    // `transaction_timeout` exists from Postgres 17 on. A new value leaves a clock that runs as it is, so the default's
    // is stopped first.
    sqlx::query(
        "SELECT CASE WHEN current_setting('server_version_num')::int >= 170000 \
                     THEN set_config('transaction_timeout', '0', true) END",
    )
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "SELECT set_config('idle_in_transaction_session_timeout', $1, true), \
         CASE WHEN current_setting('server_version_num')::int >= 170000 \
              THEN set_config('transaction_timeout', $1, true) END",
    )
    .bind(format!("{}s", 2 * RUNS.as_secs()))
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "SELECT pg_advisory_xact_lock(hashtextextended('connection_task:' || $1::uuid::text, 0))",
    )
    .bind(id)
    .execute(&mut *tx)
    .await?;
    Ok(tx)
}

/// The tasks that wait in a live workspace, the oldest first, without those whose connection has no place for them.
/// `None` on an install with more than [`one_organization`].
pub(super) async fn waiting(store: &Store) -> Result<Option<Vec<Place>>, StoreError> {
    let mut tx = store.cross_organization().await?;
    if !one_organization(&mut tx).await? {
        tx.rollback().await?;
        return Ok(None);
    }
    let rows = sqlx::query(
        "SELECT t.org_id, t.workspace_id, t.id FROM connection_tasks t \
         JOIN workspaces w ON w.org_id = t.org_id AND w.id = t.workspace_id \
             AND w.deleted_at IS NULL AND w.state <> 'deleting' \
         JOIN organizations g ON g.id = t.org_id AND g.deleted_at IS NULL AND g.state = 'active' \
         LEFT JOIN connections c ON c.org_id = t.org_id AND c.workspace_id = t.workspace_id AND c.id = t.connection_id \
         CROSS JOIN LATERAL ( \
             SELECT count(*) AS every, count(*) FILTER (WHERE o.kind = t.kind) AS same FROM connection_tasks o \
             WHERE o.org_id = t.org_id AND o.workspace_id = t.workspace_id AND o.connection_id = t.connection_id \
             AND o.claimed_at IS NOT NULL AND o.state IN ('claimed', 'expired') \
             AND o.deadline + make_interval(secs => $1) > now()) held \
         WHERE t.state = 'queued' AND t.deadline > now() \
         AND held.same < CASE t.kind WHEN 'test' THEN $3 ELSE $4 END \
         AND held.every < coalesce((c.options ->> 'read.max_sessions')::bigint, $5) \
         ORDER BY t.created_at, t.id LIMIT $2",
    )
    .bind(seconds(KEPT))
    .bind(LOOKED_AT)
    .bind(TESTS)
    .bind(LISTINGS)
    .bind(SESSIONS)
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    rows.iter()
        .map(place)
        .collect::<Result<_, _>>()
        .map(Some)
        .map_err(StoreError::from)
}

/// Whether the connection has no place for another task of the kind: `most` sessions in all, those counted too that a
/// task past its deadline may still have. Only tests and listings have a limit of their kind as well.
pub(super) async fn busy(
    conn: &mut PgConnection,
    tenant: Tenant,
    connection: Uuid,
    kind: &str,
    most: i64,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT count(*) >= $5 OR count(*) FILTER (WHERE kind = $6) >= $7 FROM connection_tasks WHERE org_id = $1 AND workspace_id = $2 \
         AND connection_id = $3 AND claimed_at IS NOT NULL AND state IN ('claimed', 'expired') \
         AND deadline + make_interval(secs => $4) > clock_timestamp()",
    )
    .bind(tenant.org_id)
    .bind(tenant.workspace_id)
    .bind(connection)
    .bind(seconds(KEPT))
    .bind(most)
    .bind(kind)
    .bind(match kind {
        Kind::TEST => TESTS,
        Kind::LISTING => LISTINGS,
        _ => i64::MAX,
    })
    .fetch_one(&mut *conn)
    .await
}

/// A task that has one of its connection's sessions.
#[derive(Debug, sqlx::FromRow)]
pub(super) struct Holding {
    pub(super) id: Uuid,
    pub(super) kind: String,
    /// In microseconds since the epoch.
    pub(super) claimed_at: i64,
    /// The compute that reads.
    pub(super) compute: Option<Uuid>,
}

/// The tasks that count against the connection's cap now, the oldest claim first.
pub(super) async fn held(
    conn: &mut PgConnection,
    tenant: Tenant,
    connection: Uuid,
) -> Result<Vec<Holding>, sqlx::Error> {
    sqlx::query_as(
        "SELECT t.id, t.kind, (extract(epoch FROM t.claimed_at) * 1000000)::bigint AS claimed_at, \
                m.compute_id AS compute \
         FROM connection_tasks t LEFT JOIN compute_members m \
             ON m.org_id = t.org_id AND m.workspace_id = t.workspace_id AND m.id = t.member_id \
         WHERE t.org_id = $1 AND t.workspace_id = $2 \
         AND t.connection_id = $3 AND t.claimed_at IS NOT NULL AND t.state IN ('claimed', 'expired') \
         AND t.deadline + make_interval(secs => $4) > clock_timestamp() ORDER BY t.claimed_at, t.id",
    )
    .bind(tenant.org_id)
    .bind(tenant.workspace_id)
    .bind(connection)
    .bind(seconds(KEPT))
    .fetch_all(&mut *conn)
    .await
}

/// Whether other tasks of the connection had its places while the waiting task `at` was there. Asked of the task's own
/// time and not of now: the others may have ended since.
async fn waited_behind(conn: &mut PgConnection, at: Place) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT count(*) >= coalesce(min((c.options ->> 'read.max_sessions')::bigint), $7) \
             OR count(*) FILTER (WHERE o.kind = t.kind AND t.kind = 'test') >= $5 \
             OR count(*) FILTER (WHERE o.kind = t.kind AND t.kind = 'listing') >= $6 \
         FROM connection_tasks t JOIN connection_tasks o ON o.org_id = t.org_id \
         AND o.workspace_id = t.workspace_id AND o.connection_id = t.connection_id AND o.id <> t.id \
         LEFT JOIN connections c ON c.org_id = t.org_id AND c.workspace_id = t.workspace_id AND c.id = t.connection_id \
         WHERE t.org_id = $1 AND t.workspace_id = $2 AND t.id = $3 AND o.claimed_at < t.deadline \
         AND CASE WHEN o.state = 'done' THEN o.ended_at ELSE o.deadline + make_interval(secs => $4) END \
             > t.created_at",
    )
    .bind(at.tenant.org_id)
    .bind(at.tenant.workspace_id)
    .bind(at.id)
    .bind(seconds(KEPT))
    .bind(TESTS)
    .bind(LISTINGS)
    .bind(SESSIONS)
    .fetch_one(&mut *conn)
    .await
}

/// Gives a waiting task to `instance`, and answers its kind and from when its [`RUNS`] count: a moment before the
/// database set the deadline, and after every wait for a lock. `None`: it is not to be had (any more).
pub(super) async fn claim(
    store: &Store,
    at: Place,
    instance: &str,
) -> Result<Option<(String, Instant)>, ApiError> {
    let Place { tenant, id } = at;
    let mut tx = begin(store, tenant).await?;
    let task: Option<(Uuid, String)> = sqlx::query_as(
        "SELECT connection_id, kind FROM connection_tasks WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
    )
    .bind(tenant.org_id)
    .bind(tenant.workspace_id)
    .bind(id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(db_failed)?;
    let Some((connection, kind)) = task else {
        return Ok(None);
    };
    // The lock is held until the claim commits, so two claims on one connection come one after the other.
    let row = store::lock(&mut tx, tenant, connection)
        .await
        .map_err(db_failed)?;
    // Only while it waits: another instance may have claimed it since it was looked up, and that one's resolve ends it.
    let waits: Option<bool> = sqlx::query_scalar(
        "SELECT true FROM connection_tasks WHERE org_id = $1 AND workspace_id = $2 AND id = $3 \
         AND state = 'queued' FOR UPDATE",
    )
    .bind(tenant.org_id)
    .bind(tenant.workspace_id)
    .bind(id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(db_failed)?;
    if waits.is_none() {
        return Ok(None);
    }
    let Some(row) = row else {
        end(&mut tx, at, End::Changed, None).await?;
        commit(tx).await?;
        return Ok(None);
    };
    let most = sessions(&row.options);
    if busy(&mut tx, tenant, connection, &kind, most)
        .await
        .map_err(db_failed)?
    {
        return Ok(None);
    }
    let from = Instant::now();
    let claimed = sqlx::query(
        "UPDATE connection_tasks SET state = 'claimed', claimed_by = $4, claimed_at = clock_timestamp(), \
         deadline = clock_timestamp() + make_interval(secs => $5) \
         WHERE org_id = $1 AND workspace_id = $2 AND id = $3 AND state = 'queued' AND deadline > clock_timestamp()",
    )
    .bind(tenant.org_id)
    .bind(tenant.workspace_id)
    .bind(id)
    .bind(instance)
    .bind(seconds(RUNS))
    .execute(&mut *tx)
    .await
    .map_err(db_failed)?
    .rows_affected()
        == 1;
    if !claimed {
        return Ok(None);
    }
    if kind == Kind::TEST {
        let scope = Scope::Workspace(tenant.workspace_id);
        operation::start(&mut tx, scope, OperationId::from_uuid(id)).await?;
    }
    commit(tx).await?;
    Ok(Some((kind, from)))
}

/// Where a task is, and whether a password may be given out on this install.
#[derive(Debug, Clone, Copy)]
pub(super) struct Held {
    pub(super) at: Place,
    pub(super) one_organization: bool,
}

/// Where the task `id` is, when `instance` has it, its deadline has not passed and it is of the `kind`, if one is asked.
pub(super) async fn held_by(
    store: &Store,
    id: Uuid,
    instance: &str,
    kind: Option<&str>,
) -> Result<Option<Held>, StoreError> {
    let mut tx = store.cross_organization().await?;
    let row = sqlx::query(
        "SELECT org_id, workspace_id, id FROM connection_tasks \
         WHERE id = $1 AND state = 'claimed' AND claimed_by = $2 AND deadline > now() \
         AND kind = coalesce($3, kind)",
    )
    .bind(id)
    .bind(instance)
    .bind(kind)
    .fetch_optional(&mut *tx)
    .await?;
    let one_organization = one_organization(&mut tx).await?;
    tx.commit().await?;
    row.as_ref()
        .map(|row| {
            Ok::<_, sqlx::Error>(Held {
                at: place(row)?,
                one_organization,
            })
        })
        .transpose()
        .map_err(StoreError::from)
}

/// What a task is given once.
#[derive(Debug)]
pub(super) struct Release {
    pub(super) connection: Uuid,
    /// The catalog that a listing is of; `None` for a test.
    pub(super) catalog: Option<Uuid>,
    pub(super) options: Options,
    pub(super) slot: String,
    pub(super) secret: Uuid,
    pub(super) secret_version: i64,
    pub(super) by: Uuid,
}

/// Whether the connection is there still, in a live workspace of a live organization. The three rows are held until the
/// transaction ends, so none of them goes before its commit.
pub(super) async fn there(
    conn: &mut PgConnection,
    tenant: Tenant,
    connection: Uuid,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT true FROM connections c \
         JOIN workspaces w ON w.org_id = c.org_id AND w.id = c.workspace_id \
             AND w.deleted_at IS NULL AND w.state <> 'deleting' \
         JOIN organizations g ON g.id = c.org_id AND g.deleted_at IS NULL AND g.state = 'active' \
         WHERE c.org_id = $1 AND c.workspace_id = $2 AND c.id = $3 FOR SHARE OF c, w, g",
    )
    .bind(tenant.org_id)
    .bind(tenant.workspace_id)
    .bind(connection)
    .fetch_optional(&mut *conn)
    .await
    .map(|there: Option<bool>| there.is_some())
}

/// Marks the task's secret as given out, before it is opened. `None`: it was already, or `instance` does not have the task (any more).
pub(super) async fn release(
    conn: &mut PgConnection,
    at: Place,
    instance: &str,
) -> Result<Option<Release>, sqlx::Error> {
    let row = sqlx::query(
        "UPDATE connection_tasks SET released_at = clock_timestamp() \
         WHERE org_id = $1 AND workspace_id = $2 AND id = $3 AND released_at IS NULL AND state = 'claimed' \
         AND claimed_by = $4 AND deadline > clock_timestamp() \
         RETURNING connection_id, catalog_id, options::text AS options, slot, secret_id, secret_version, created_by",
    )
    .bind(at.tenant.org_id)
    .bind(at.tenant.workspace_id)
    .bind(at.id)
    .bind(instance)
    .fetch_optional(&mut *conn)
    .await?;
    row.map(|row| {
        let options: String = row.try_get("options")?;
        Ok(Release {
            connection: row.try_get("connection_id")?,
            catalog: row.try_get("catalog_id")?,
            options: serde_json::from_str(&options)
                .map_err(|e| sqlx::Error::Decode(Box::new(e)))?,
            slot: row.try_get("slot")?,
            secret: row.try_get("secret_id")?,
            secret_version: row.try_get("secret_version")?,
            by: row.try_get("created_by")?,
        })
    })
    .transpose()
}

/// Marks the task's value as open, and says how many seconds the task has left and the receipt that goes out with the
/// value. `None`: `instance` does not have the task any more, so the value goes nowhere.
pub(super) async fn opened(
    conn: &mut PgConnection,
    at: Place,
    instance: &str,
) -> Result<Option<(f64, String)>, sqlx::Error> {
    sqlx::query_as(
        "UPDATE connection_tasks SET opened_at = clock_timestamp(), receipt = gen_random_uuid() \
         WHERE org_id = $1 AND workspace_id = $2 AND id = $3 AND released_at IS NOT NULL AND opened_at IS NULL \
         AND state = 'claimed' AND claimed_by = $4 AND deadline > clock_timestamp() \
         RETURNING extract(epoch FROM deadline - clock_timestamp())::float8, receipt::text",
    )
    .bind(at.tenant.org_id)
    .bind(at.tenant.workspace_id)
    .bind(at.id)
    .bind(instance)
    .fetch_optional(&mut *conn)
    .await
}

/// The receipt that went out with the task's value. `None`: none did.
pub(super) async fn receipt(
    conn: &mut PgConnection,
    at: Place,
) -> Result<Option<String>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT receipt::text FROM connection_tasks WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
    )
    .bind(at.tenant.org_id)
    .bind(at.tenant.workspace_id)
    .bind(at.id)
    .fetch_optional(&mut *conn)
    .await
    .map(Option::flatten)
}

/// How a task ends.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum End {
    /// Its instance reported that every check passed that has to.
    Passed,
    /// Its instance reported a failure.
    Failed(Value),
    /// Its connection was deleted, or its secret is not the one it was made for any more. For a rotation also: its
    /// connection was changed.
    Changed,
    /// Its secret could not be opened.
    SecretUnavailable,
    /// It waited too long, behind another one of its connection or not.
    Waited { busy: bool },
    /// Its instance did not report its end in time.
    Lost,
}

impl End {
    /// The row's last state. An expired task that was claimed keeps its connection's place for [`KEPT`].
    fn state(&self) -> &'static str {
        match self {
            Self::Waited { .. } | Self::Lost => "expired",
            _ => "done",
        }
    }

    /// Why a listing that ends like this has no answer: the word its row keeps.
    fn failure(&self) -> Option<&'static str> {
        Some(match self {
            Self::Passed | Self::Failed(_) => return None,
            Self::Changed => "changed",
            Self::SecretUnavailable => "secret_unavailable",
            Self::Waited { busy: false } => "no_worker",
            Self::Waited { busy: true } => "cap_busy",
            Self::Lost => "worker_lost",
        })
    }

    /// The outcome of the operation. `rotation`: what became of the new password, when the task tried one.
    fn outcome(&self, rotation: Option<Settled>) -> Outcome {
        let rotates = rotation.is_some();
        // Changed says it itself: the old password may be gone as well.
        let kept = match rotation {
            Some(Settled::Dropped) if *self != Self::Changed => {
                " The old password is still in use."
            }
            _ => "",
        };
        let again = if rotates {
            "Start the rotation again."
        } else {
            "Test the connection again."
        };
        let (code, class, message, hint) = match self {
            Self::Passed => return Outcome::Succeeded(None),
            Self::Failed(failure) => {
                let mut failure = failure.clone();
                if let Some(failure) = failure.as_object_mut() {
                    if let Some(message) = failure.get("message").and_then(Value::as_str) {
                        let message = format!("{message}{kept}");
                        failure.insert("message".to_owned(), json!(message));
                    }
                    failure.insert("support_id".to_owned(), json!(new_support_id().to_string()));
                }
                return Outcome::Failed(failure);
            }
            Self::Changed if rotates => (
                ErrorCode::Conflict,
                CHANGED,
                "The connection or its secret was changed or deleted before the rotation ended, so the new password \
                 was not saved.",
                "Look at the connection, then start the rotation again.",
            ),
            Self::Changed => (
                ErrorCode::Conflict,
                CHANGED,
                "The connection was deleted, or its secret changed, before the test ran.",
                again,
            ),
            Self::SecretUnavailable => (
                ErrorCode::Unavailable,
                SECRET_UNAVAILABLE,
                "The connection's secret could not be opened.",
                "Ask the platform's administrator to look at `platformd`'s log.",
            ),
            Self::Waited { busy: false } => (
                ErrorCode::Unavailable,
                NO_WORKER,
                "No data plane took the test in time.",
                "This release has no part that runs tests yet.",
            ),
            Self::Waited { busy: true } => (
                ErrorCode::NotReady,
                BUSY,
                "Another test of this connection ran while this one waited.",
                if rotates {
                    again
                } else {
                    "Test the connection again when that one has ended."
                },
            ),
            Self::Lost => (
                ErrorCode::Unavailable,
                LOST,
                "The test did not end in time.",
                again,
            ),
        };
        Outcome::Failed(json!({
            "code": code,
            "class": class,
            "message": format!("{message}{kept}"),
            "hint": hint,
            "support_id": new_support_id().to_string(),
        }))
    }
}

/// Ends an open task in the caller's transaction and answers what [`end`] needs of it; `None` when it had ended.
/// `failure` is kept for a listing and a read only: a test's failure is its operation's.
pub(super) async fn close(
    conn: &mut PgConnection,
    at: Place,
    state: &str,
    failure: Option<&str>,
) -> Result<Option<PgRow>, sqlx::Error> {
    sqlx::query(
        "UPDATE connection_tasks SET state = $4, ended_at = clock_timestamp(), \
         failure = CASE WHEN kind IN ('listing', 'read') THEN $5 END \
         WHERE org_id = $1 AND workspace_id = $2 AND id = $3 AND state IN ('queued', 'claimed') \
         RETURNING kind, rotates, secret_id, secret_version, connection_id, connection_version",
    )
    .bind(at.tenant.org_id)
    .bind(at.tenant.workspace_id)
    .bind(at.id)
    .bind(state)
    .bind(failure)
    .fetch_optional(&mut *conn)
    .await
}

/// Ends an open task and the operation of a test, in the caller's transaction. The password that a rotation tried is kept
/// or deleted in the same transaction, so no reader sees one without the other.
pub(super) async fn end(
    tx: &mut TenantTx,
    at: Place,
    mut how: End,
    progress: Option<&Value>,
) -> Result<bool, ApiError> {
    let Place { tenant, id } = at;
    let ended = close(tx, at, how.state(), how.failure())
        .await
        .map_err(db_failed)?;
    let Some(ended) = ended else {
        return Ok(false);
    };
    if ended.try_get::<String, _>("kind").map_err(db_failed)? != Kind::TEST {
        return Ok(true);
    }
    let rotation = match tried(&ended).map_err(db_failed)? {
        Some(tried) => Some(
            rotation::settle(tx, tenant, tried, how == End::Passed)
                .await
                .map_err(db_failed)?,
        ),
        None => None,
    };
    // Whatever the test said: it was a test of what is not there any more.
    if rotation == Some(Settled::Changed) {
        how = End::Changed;
    }
    let scope = Scope::Workspace(tenant.workspace_id);
    let operation = OperationId::from_uuid(id);
    if progress.is_some() {
        operation::report(tx, scope, operation, progress).await?;
    }
    let outcome = how.outcome(rotation);
    let done = operation::finish(tx, scope, operation, &outcome).await?;
    record_operation_end(tx, scope, &done, &outcome, None).await?;
    Ok(true)
}

/// The version that a task's row tries, when it is a rotation's.
fn tried(row: &PgRow) -> Result<Option<Tried>, sqlx::Error> {
    if !row.try_get::<bool, _>("rotates")? {
        return Ok(None);
    }
    Ok(Some(Tried {
        secret: row.try_get("secret_id")?,
        version: row.try_get("secret_version")?,
        connection: row.try_get("connection_id")?,
        connection_version: row.try_get("connection_version")?,
    }))
}

/// Whether the task is claimed by `instance` still. The row is locked until the transaction ends.
pub(super) async fn hold(
    conn: &mut PgConnection,
    at: Place,
    instance: &str,
) -> Result<Option<()>, sqlx::Error> {
    sqlx::query(
        "SELECT 1 FROM connection_tasks WHERE org_id = $1 AND workspace_id = $2 \
         AND id = $3 AND state = 'claimed' AND claimed_by = $4 AND deadline > clock_timestamp() FOR UPDATE",
    )
    .bind(at.tenant.org_id)
    .bind(at.tenant.workspace_id)
    .bind(at.id)
    .bind(instance)
    .fetch_optional(&mut *conn)
    .await
    .map(|row| row.map(|_| ()))
}

pub(super) async fn begin(store: &Store, tenant: Tenant) -> Result<TenantTx, ApiError> {
    store
        .workspace(tenant.org_id, tenant.workspace_id)
        .await
        .map_err(super::store_failed)
}

pub(super) async fn commit(tx: TenantTx) -> Result<(), ApiError> {
    tx.commit().await.map_err(super::store_failed)
}

/// Ends one task when it is still over its time.
pub(super) async fn expire(store: &Store, at: Place) -> Result<(), ApiError> {
    let Place { tenant, id } = at;
    let mut tx = begin(store, tenant).await?;
    // The end of a rotation locks the connection. A claim locks it before the task, so this does too: the other way
    // round, each could wait for the other.
    sqlx::query(
        "SELECT 1 FROM connection_tasks t JOIN connections c ON c.org_id = t.org_id \
         AND c.workspace_id = t.workspace_id AND c.id = t.connection_id \
         WHERE t.org_id = $1 AND t.workspace_id = $2 AND t.id = $3 AND t.rotates FOR SHARE OF c",
    )
    .bind(tenant.org_id)
    .bind(tenant.workspace_id)
    .bind(id)
    .execute(&mut *tx)
    .await
    .map_err(db_failed)?;
    let state: Option<String> = sqlx::query_scalar(
        "SELECT state FROM connection_tasks WHERE org_id = $1 AND workspace_id = $2 AND id = $3 \
         AND state IN ('queued', 'claimed') AND deadline <= clock_timestamp() FOR UPDATE",
    )
    .bind(tenant.org_id)
    .bind(tenant.workspace_id)
    .bind(id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(db_failed)?;
    let Some(state) = state else { return Ok(()) };
    let how = if state == "queued" {
        End::Waited {
            busy: waited_behind(&mut tx, at).await.map_err(db_failed)?,
        }
    } else {
        End::Lost
    };
    end(&mut tx, at, how, None).await?;
    commit(tx).await
}

/// The housekeeping of the tasks: ends the ones whose time is up, and removes the rows when their operations go.
///
/// The housekeeping loop's transaction only reads. Each end is a transaction of its own that asks the row's state
/// again, so a worker that lost its claim ends nothing twice.
#[derive(Debug, Clone)]
pub struct TaskExpiry {
    store: Store,
}

impl TaskExpiry {
    /// The housekeeping over every workspace of `store`.
    #[must_use]
    pub fn new(store: Store) -> Self {
        Self { store }
    }

    /// Removes a workspace's rows that are older than their operations are kept.
    async fn remove(&self, tenant: Tenant) -> Result<(), ApiError> {
        let mut tx = begin(&self.store, tenant).await?;
        sqlx::query(
            "DELETE FROM connection_tasks WHERE org_id = $1 AND workspace_id = $2 \
             AND state IN ('done', 'expired') AND created_at <= now() - make_interval(secs => $3)",
        )
        .bind(tenant.org_id)
        .bind(tenant.workspace_id)
        .bind(OPERATION_KEPT.as_secs_f64())
        .execute(&mut *tx)
        .await
        .map_err(db_failed)?;
        commit(tx).await
    }

    async fn step(&self, tx: &mut CrossOrgTx) -> Result<Step, StoreError> {
        let over = sqlx::query(
            "SELECT org_id, workspace_id, id FROM connection_tasks \
             WHERE state IN ('queued', 'claimed') AND deadline <= clock_timestamp() ORDER BY deadline, id LIMIT $1",
        )
        .bind(BATCH)
        .fetch_all(&mut **tx)
        .await?;
        let old = sqlx::query(
            "SELECT DISTINCT org_id, workspace_id FROM connection_tasks WHERE state IN ('done', 'expired') \
             AND created_at <= now() - make_interval(secs => $1) LIMIT $2",
        )
        .bind(OPERATION_KEPT.as_secs_f64())
        .bind(BATCH)
        .fetch_all(&mut **tx)
        .await?;
        let mut failed = None;
        for row in &over {
            // The first failure is told at the end: one task that cannot be ended keeps none of the others.
            if let Err(e) = expire(&self.store, place(row)?).await {
                failed = failed.or(Some(e));
            }
        }
        for row in &old {
            let tenant = Tenant {
                org_id: row.try_get("org_id")?,
                workspace_id: row.try_get("workspace_id")?,
            };
            if let Err(e) = self.remove(tenant).await {
                failed = failed.or(Some(e));
            }
        }
        if let Some(e) = failed {
            return Err(StoreError::Refused(format!(
                "connection tasks: a task could not be ended or removed: {}",
                e.message()
            )));
        }
        let full = |rows: usize| i64::try_from(rows).is_ok_and(|n| n >= BATCH);
        Ok(if full(over.len()) || full(old.len()) {
            Step::More
        } else {
            Step::Done
        })
    }
}

impl Work for TaskExpiry {
    fn name(&self) -> &'static str {
        "catalog.connection_tasks"
    }

    fn period(&self) -> jiff::SignedDuration {
        jiff::SignedDuration::from_secs(5)
    }

    fn run<'a>(
        &'a self,
        tx: &'a mut CrossOrgTx,
        _now: jiff::Timestamp,
    ) -> BoxFuture<'a, Result<Step, StoreError>> {
        Box::pin(self.step(tx))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::connections::check::Manifest;

    #[test]
    fn a_connection_that_sets_no_cap_has_the_manifests() {
        let none = Options::default();
        let shown = Manifest::of("postgres").map(|m| sessions(&m.answered(&none, true)));
        assert_eq!(shown, Some(SESSIONS));
        assert_eq!(sessions(&none), SESSIONS);
        let one = [("read.max_sessions".to_owned(), json!(1))].into_iter();
        assert_eq!(sessions(&one.collect()), 1);
    }
}
