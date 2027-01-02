// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Steps 7 and 8 of the commit path: the one short transaction that swaps the metadata
//! pointers and writes what a commit leaves behind (`commit_log`, the audit record and the outbox events
//! (`crate::iceberg::trace`), the schema's byte total).
//!
//! **Locks, in this order:** the workspace (`FOR SHARE`), for a caller's commit through a branch its `branches` row
//! (`FOR SHARE`, so a discard waits for the commit or refuses it), the schemas in id order (`FOR NO KEY UPDATE`: step 8 adds
//! to their byte totals, and two commits that both held `FOR SHARE` would deadlock on that write), the caller's
//! rows ([`Recheck`]), the live tables' `objects` rows in id order (`FOR SHARE`), then the staged tables' rows and
//! the swaps in id order. A branch create takes the `tables` rows `FOR SHARE` in the same order
//! (`crate::branches::store`); a swap that removes snapshots reads the table's branches after it has the row. After a
//! table's swap, what its rules read (`crate::quality`).
//!
//! A commit refused here leaves the metadata file of step 6a behind, so the refusal is recorded in
//! `refused_commits` in a transaction of its own. A failure of the database is not: before `COMMIT` the insert
//! needs the same database, and after it the outcome may be unknown (four cases).

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::pin::Pin;
use std::time::{Duration, Instant};

use krishiv_platform_api::{Caller, CallerToken};
use krishiv_platform_store::outbox::{self, NewEvent};
use krishiv_platform_store::{Store, StoreError, TenantTx};
use krishiv_platform_types::{BranchId, PlatformId};
use sqlx::PgConnection;
use uuid::Uuid;

use crate::branches::store::pins;
use crate::iceberg::cap::Sent;
use crate::iceberg::commit::admission::{AdmissionFlags, AdmissionRefusal, admit};
use crate::iceberg::commit::hooks::{HookRefusal, RemovedSnapshots};
use crate::iceberg::commit::requirements::CommitFailed;
use crate::iceberg::commit::stats::{CommitStats, Moved};
use crate::iceberg::error::IcebergError;
use crate::iceberg::trace::{self, Act, Subject};
use crate::quality;
use crate::quota::{ByteSource, add_bytes, lock_holders, of_schema};

/// Step 7 begins within this of the metadata write's start.
pub const BEGIN_WITHIN: Duration = Duration::from_secs(30);

/// `COMMIT` is sent within this of the metadata write's start.
pub const COMMIT_WITHIN: Duration = Duration::from_secs(35);

/// A future on the swap's transaction.
pub type TxFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, sqlx::Error>> + Send + 'a>>;

/// What the swap asks of other modules inside its transaction, over the connection it is given.
pub trait Recheck: Send + Sync {
    /// The caller's flags, and `schema_frozen` when any of `schemas` (the schemas of the tables committed to, in id
    /// order) is a frozen personal schema. In step 2 they are read in the step's transaction; in step 7 from rows
    /// locked `FOR SHARE` (the principal, the token, the freezes; the schemas the swap has just locked), so a change
    /// that commits first is seen and one that comes later waits. `table_reconciling` is the commit path's own.
    fn flags<'a>(
        &'a self,
        conn: &'a mut PgConnection,
        schemas: &'a [Uuid],
    ) -> TxFuture<'a, AdmissionFlags>;

    /// Hook (f): whether the workspace's tracking lease row, read `FOR SHARE`, has this epoch and is unexpired by
    /// `clock_timestamp()`.
    fn tracking_lease<'a>(&'a self, conn: &'a mut PgConnection, epoch: i64) -> TxFuture<'a, bool>;

    /// The first of `tables` that takes no commit because a row filter or a column mask reached a source of it: it is
    /// blocked, or was after the run that fills it started. What it read stays locked `FOR SHARE`. `None` where no
    /// table is filled by a pipeline.
    fn blocked<'a>(
        &'a self,
        _conn: &'a mut PgConnection,
        _tables: &'a [Uuid],
    ) -> TxFuture<'a, Option<Uuid>> {
        Box::pin(async { Ok(None) })
    }
}

/// Who commits. A request's commit is [`Committer::Caller`]'s; only the platform's own work, which no route starts,
/// is a [`Committer::Work`] (`branches::cleanup`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Committer {
    /// A principal.
    Caller {
        /// Its id.
        principal: Uuid,
        /// The bearer token the request was sent with; `None` for a session.
        token: Option<CallerToken>,
    },
    /// The platform's own work of this name (the name rule of `queue_tasks`). No principal commits: the log names the
    /// work, the freezes hold it as they hold a caller. Its metadata file counts in the schema's
    /// byte total, but no quota refuses it.
    Work(&'static str),
}

impl Committer {
    /// The caller of a request, sent with `token`.
    #[must_use]
    pub fn caller(caller: &Caller, token: Option<CallerToken>) -> Self {
        Self::Caller {
            principal: caller.principal_id,
            token,
        }
    }

    /// The principal; `None` for a work.
    #[must_use]
    pub fn principal(&self) -> Option<Uuid> {
        match self {
            Self::Caller { principal, .. } => Some(*principal),
            Self::Work(_) => None,
        }
    }

    /// The work's name; `None` for a caller.
    #[must_use]
    pub fn work(&self) -> Option<&'static str> {
        match self {
            Self::Caller { .. } => None,
            Self::Work(name) => Some(name),
        }
    }

    /// The `actor` of an outbox event.
    pub(crate) fn actor(&self) -> serde_json::Value {
        match self {
            Self::Caller { principal, .. } => {
                serde_json::json!({ "principal_id": principal.to_string() })
            }
            Self::Work(name) => serde_json::json!({ "system": name }),
        }
    }
}

/// One table's swap.
#[derive(Debug, Clone)]
pub struct TableSwap {
    /// The table.
    pub table_id: Uuid,
    /// Its schema, as step 1 resolved it.
    pub schema_id: Uuid,
    /// Its full name, as step 1 resolved it, for the audit record.
    pub full_name: String,
    /// The table is a staged create and this is its first commit.
    pub staged: bool,
    /// The metadata file the commit was built on; `None` for a first commit.
    pub base: Option<String>,
    /// The metadata file step 6a wrote.
    pub metadata_location: String,
    /// The current snapshot of the new metadata.
    pub snapshot_id: Option<i64>,
    /// The bytes of every data, delete and metadata file the commit adds.
    pub added_bytes: i64,
    /// The write it belongs to.
    pub write_id: Option<Uuid>,
    /// The write's last commit.
    pub last: bool,
    /// Hook (f)'s tracking epoch.
    pub tracking_epoch: Option<i64>,
    /// What hook (g) is run again on.
    pub removed: RemovedSnapshots,
    /// What the new head of `main` says of the data; `None` when the head did not change.
    pub stats: Option<CommitStats>,
    /// The commit changed the table's columns, which marks its certification.
    pub reshaped: bool,
}

/// A table a commit of several names without changing it: its requirements held on `base`, and the commit happens only
/// if they still do.
#[derive(Debug, Clone)]
pub struct Unchanged {
    /// The table.
    pub table_id: Uuid,
    /// Its schema, as step 1 resolved it.
    pub schema_id: Uuid,
    /// Its full name, as step 1 resolved it, for the message of a refusal.
    pub full_name: String,
    /// The metadata file its requirements were checked against.
    pub base: String,
}

/// A commit of one table, or of several in one transaction.
#[derive(Debug, Clone)]
pub struct Commit {
    /// The organization.
    pub org_id: Uuid,
    /// The workspace.
    pub workspace_id: Uuid,
    /// Who commits.
    pub by: Committer,
    /// The branch the commit is made through, or whose ref it removes: whoever starts work on a change of `main`
    /// skips it. `None` for a commit on the table itself.
    pub branch_id: Option<Uuid>,
    /// The request's client, address and user agent, for the audit record; the default for the platform's own work.
    pub sent: Sent,
    /// The compute member that sent it.
    pub compute_member: Option<String>,
    /// The request's support id.
    pub support_id: String,
    /// When step 6a began to write the first metadata file, on the monotonic clock.
    pub write_started: Instant,
    /// The tables it changes.
    pub tables: Vec<TableSwap>,
    /// The tables it only has requirements on: nothing is written or logged for them.
    pub unchanged: Vec<Unchanged>,
}

impl Commit {
    /// Whether it names more than one table, so that a refusal has to say which one it is about.
    #[must_use]
    pub fn several(&self) -> bool {
        self.tables.len() + self.unchanged.len() > 1
    }
}

/// A commit that did not happen, or whose outcome is unknown.
#[derive(Debug)]
pub struct Refused {
    /// Why, for the client.
    pub error: IcebergError,
    /// The refusal could not be recorded in `refused_commits`: the metadata file has no record and pages when a
    /// maintenance run finds it.
    pub unrecorded: Option<StoreError>,
    /// `refused_commits` holds the refusal. False for a failure of the store or an unknown answer to
    /// `COMMIT`, which are not recorded, and when recording failed.
    pub recorded: bool,
}

/// How an attempt ended, short of success.
enum Stop {
    /// The commit did not happen; recorded.
    Refuse(IcebergError),
    /// The store failed, or the answer to `COMMIT` is unknown; not recorded.
    Fail(IcebergError),
}

impl Stop {
    /// With the table it is about, when the commit has more than one.
    fn in_table(self, commit: &Commit, table: &Member<'_>) -> Self {
        match self {
            Self::Refuse(e) if commit.several() => Self::Refuse(e.in_table(table.full_name())),
            stop => stop,
        }
    }
}

/// A table of a commit.
enum Member<'a> {
    /// One that gets a new metadata file.
    Swap(&'a TableSwap),
    /// One whose requirements must still hold.
    Same(&'a Unchanged),
}

impl Member<'_> {
    fn table_id(&self) -> Uuid {
        match self {
            Self::Swap(t) => t.table_id,
            Self::Same(t) => t.table_id,
        }
    }

    fn schema_id(&self) -> Uuid {
        match self {
            Self::Swap(t) => t.schema_id,
            Self::Same(t) => t.schema_id,
        }
    }

    fn full_name(&self) -> &str {
        match self {
            Self::Swap(t) => &t.full_name,
            Self::Same(t) => &t.full_name,
        }
    }

    /// Whether this commit makes it live.
    fn staged(&self) -> bool {
        matches!(self, Self::Swap(t) if t.staged)
    }
}

impl From<sqlx::Error> for Stop {
    fn from(e: sqlx::Error) -> Self {
        if is_timeout(&e) {
            Self::Refuse(IcebergError::CommitDeadline)
        } else {
            Self::Fail(e.into())
        }
    }
}

impl From<StoreError> for Stop {
    fn from(e: StoreError) -> Self {
        match e {
            StoreError::Database(e) => e.into(),
            e => Self::Fail(e.into()),
        }
    }
}

impl From<IcebergError> for Stop {
    fn from(e: IcebergError) -> Self {
        Self::Refuse(e)
    }
}

/// Whether the error is the pool's wait or one of the transaction's timeouts: `lock_not_available`,
/// `query_canceled`, `idle_in_transaction_session_timeout`, `transaction_timeout`. Each is raised before a commit
/// record is written, so as the answer to `COMMIT` it still says the commit did not happen.
fn is_timeout(e: &sqlx::Error) -> bool {
    match e {
        sqlx::Error::PoolTimedOut => true,
        sqlx::Error::Database(d) => {
            matches!(
                d.code().as_deref(),
                Some("55P03" | "57014" | "25P03" | "25P04")
            )
        }
        _ => false,
    }
}

/// Runs steps 7 and 8, and records a refusal.
///
/// # Errors
/// [`Refused`]: [`IcebergError::CommitFailed`] when another commit won, the table moved or the stage expired;
/// [`IcebergError::Admission`] for a flag set since step 2; [`IcebergError::NoSuchTable`] when the workspace, the
/// schema or the table went; [`IcebergError::Hook`] for a lost tracking lease or a snapshot a branch made since step 6
/// stands on; [`IcebergError::CommitDeadline`];
/// [`IcebergError::BadRequest`] for a table named twice; the store failed.
pub async fn swap(store: &Store, recheck: &dyn Recheck, commit: &Commit) -> Result<(), Refused> {
    match attempt(store, recheck, commit).await {
        Ok(()) => Ok(()),
        Err(Stop::Fail(error)) => Err(Refused {
            error,
            unrecorded: None,
            recorded: false,
        }),
        Err(Stop::Refuse(error)) => Err(refuse(store, commit, error).await),
    }
}

/// Records a commit that stopped after step 6a began and whose metadata file may be there.
pub async fn refuse(store: &Store, commit: &Commit, error: IcebergError) -> Refused {
    let unrecorded = record_refused(store, commit, &error).await.err();
    Refused {
        error,
        recorded: unrecorded.is_none(),
        unrecorded,
    }
}

async fn attempt(store: &Store, recheck: &dyn Recheck, commit: &Commit) -> Result<(), Stop> {
    // One order for every commit, so that two that share tables wait for each other and do not deadlock.
    let mut tables: Vec<Member<'_>> = commit
        .tables
        .iter()
        .map(Member::Swap)
        .chain(commit.unchanged.iter().map(Member::Same))
        .collect();
    tables.sort_by_key(Member::table_id);
    if tables
        .windows(2)
        .any(|w| matches!(w, [a, b] if a.table_id() == b.table_id()))
    {
        return Err(IcebergError::BadRequest("a table is named twice".to_owned()).into());
    }
    if commit.write_started.elapsed() >= BEGIN_WITHIN {
        return Err(IcebergError::CommitDeadline.into());
    }
    let mut tx = store.workspace(commit.org_id, commit.workspace_id).await?;
    set_timeouts(&mut tx).await?;
    lock(&mut tx, recheck, commit, &tables).await?;
    let mut added: BTreeMap<Uuid, i64> = BTreeMap::new();
    for member in &tables {
        let table = match member {
            Member::Swap(table) => table,
            Member::Same(table) => {
                still(&mut tx, table)
                    .await
                    .map_err(|stop| stop.in_table(commit, member))?;
                continue;
            }
        };
        let swapped = swap_one(&mut tx, table)
            .await
            .map_err(|stop| stop.in_table(commit, member))?;
        log(&mut tx, commit, table, swapped.seq).await?;
        audit(&mut tx, commit, table, &swapped).await?;
        if let Some(stats) = &table.stats {
            record_stats(&mut tx, commit, table.table_id, swapped.seq, stats).await?;
            let key = quality::Key {
                org: commit.org_id,
                workspace: commit.workspace_id,
                table: table.table_id,
            };
            quality::apply(&mut tx, key, stats, None).await?;
        }
        let total = added.entry(table.schema_id).or_default();
        *total = total.saturating_add(table.added_bytes);
    }
    lock_holders(&mut tx, &added.keys().copied().collect::<Vec<_>>()).await?;
    for (schema, bytes) in added {
        // The schemas are locked since `lock`: a volume upload that took the room this commit saw before the lock
        // has committed by now, so the room is read again here, before any byte or delta row is written.
        if let Some(room) = of_schema(&mut tx, schema).await?
            && let Err(over) = room.admit(bytes)
        {
            let refusal = HookRefusal::QuotaExceeded {
                scope: "schema",
                limit: u64::try_from(over.limit).unwrap_or(0),
                room: u64::try_from(over.room).unwrap_or(0),
                adding: u64::try_from(over.adding).unwrap_or(0),
            };
            return Err(IcebergError::from(refusal).into());
        }
        add_bytes(&mut tx, schema, bytes, ByteSource::Commit).await?;
    }
    if commit.write_started.elapsed() >= COMMIT_WITHIN {
        // `COMMIT` was never sent, so the commit did not happen whether or not the rollback answers: a failed
        // rollback ends the connection, which ends the transaction too. Either way the refusal is recorded.
        let _ = tx.rollback().await;
        return Err(IcebergError::CommitDeadline.into());
    }
    tx.commit().await?;
    Ok(())
}

/// Step 6's timeouts, for this transaction. `transaction_timeout` exists from Postgres 17 on.
async fn set_timeouts(conn: &mut PgConnection) -> Result<(), sqlx::Error> {
    sqlx::query(
        "SELECT set_config('lock_timeout', '1s', true), set_config('statement_timeout', '3s', true), \
         set_config('idle_in_transaction_session_timeout', '2s', true), \
         CASE WHEN current_setting('server_version_num')::int >= 170000 \
              THEN set_config('transaction_timeout', '5s', true) END",
    )
    .execute(conn)
    .await?;
    Ok(())
}

/// Locks the rows the commit stands on and checks their flags again.
async fn lock(
    tx: &mut TenantTx,
    recheck: &dyn Recheck,
    commit: &Commit,
    tables: &[Member<'_>],
) -> Result<(), Stop> {
    let gone = |id: Uuid| Stop::from(IcebergError::NoSuchTable(id.to_string()));
    let first = tables.first().map_or(Uuid::nil(), Member::table_id);
    let workspace: Option<Uuid> = sqlx::query_scalar(
        "SELECT id FROM workspaces WHERE id = $1 AND deleted_at IS NULL AND state = 'active' FOR SHARE",
    )
    .bind(commit.workspace_id)
    .fetch_optional(&mut **tx)
    .await?;
    if workspace.is_none() {
        return Err(gone(first));
    }
    // A caller's commit through a branch lands before the branch's discard, whose housekeeping then finds the ref, or not
    // at all. The housekeeping's own commit is for a branch that is already being discarded.
    if let Some(branch) = commit.branch_id
        && commit.by.work().is_none()
    {
        let live: Option<Uuid> = sqlx::query_scalar(
            "SELECT id FROM branches \
             WHERE id = $1 AND state = 'live' AND expires_at > clock_timestamp() FOR SHARE",
        )
        .bind(branch)
        .fetch_optional(&mut **tx)
        .await?;
        if live.is_none() {
            let branch = BranchId::from_uuid(branch).to_string();
            return Err(IcebergError::NoSuchWarehouse(branch).into());
        }
    }
    let schemas: Vec<Uuid> = tables
        .iter()
        .map(Member::schema_id)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    for &schema in &schemas {
        let live: Option<Uuid> = sqlx::query_scalar(
            "SELECT id FROM schemas WHERE id = $1 AND deleted_at IS NULL FOR NO KEY UPDATE",
        )
        .bind(schema)
        .fetch_optional(&mut **tx)
        .await?;
        if live.is_none() {
            let Some(table) = tables.iter().find(|t| t.schema_id() == schema) else {
                return Err(gone(first));
            };
            return Err(gone(table.table_id()).in_table(commit, table));
        }
    }
    let flags = recheck.flags(tx, &schemas).await?;
    admit(&flags).map_err(IcebergError::from)?;
    for table in &commit.tables {
        if let Some(epoch) = table.tracking_epoch
            && !recheck.tracking_lease(tx, epoch).await?
        {
            return Err(IcebergError::from(HookRefusal::TrackingLeaseLost).into());
        }
    }
    for table in tables.iter().filter(|t| !t.staged()) {
        let schema: Option<Uuid> = sqlx::query_scalar(
            "SELECT schema_id FROM objects WHERE id = $1 AND state = 'live' AND deleted_at IS NULL FOR SHARE",
        )
        .bind(table.table_id())
        .fetch_optional(&mut **tx)
        .await
        .map_err(|e| Stop::from(e).in_table(commit, table))?;
        match schema {
            None => return Err(gone(table.table_id()).in_table(commit, table)),
            Some(schema) if schema != table.schema_id() => {
                return Err(
                    conflict("the table was moved to another schema").in_table(commit, table)
                );
            }
            Some(_) => {}
        }
    }
    let ids: Vec<Uuid> = tables.iter().map(Member::table_id).collect();
    if let Some(id) = recheck.blocked(tx, &ids).await? {
        let blocked = Stop::from(IcebergError::PolicyBlocked);
        return Err(match tables.iter().find(|t| t.table_id() == id) {
            Some(table) => blocked.in_table(commit, table),
            None => blocked,
        });
    }
    Ok(())
}

fn conflict(what: &str) -> Stop {
    IcebergError::from(CommitFailed(what.to_owned())).into()
}

/// Whether a table the commit does not change still has the metadata its requirements were checked against. Its row
/// stays locked, so no commit to it lands before this one.
async fn still(tx: &mut TenantTx, table: &Unchanged) -> Result<(), Stop> {
    let row: Option<(Option<String>, bool)> = sqlx::query_as(
        "SELECT metadata_location, reconciling FROM tables WHERE object_id = $1 FOR SHARE",
    )
    .bind(table.table_id)
    .fetch_optional(&mut **tx)
    .await?;
    match row {
        Some((_, true)) => Err(IcebergError::from(AdmissionRefusal::TableReconciling).into()),
        Some((base, false)) if base.as_deref() == Some(table.base.as_str()) => Ok(()),
        _ => Err(conflict("the table was committed to meanwhile")),
    }
}

/// A table after its swap.
struct Swapped {
    /// Its new `metadata_version`.
    seq: i64,
    /// Its `objects` row's version, when this commit made it live.
    created: Option<i64>,
}

/// Swaps one table's pointer.
async fn swap_one(tx: &mut TenantTx, table: &TableSwap) -> Result<Swapped, Stop> {
    let mut created = None;
    if table.staged {
        created = sqlx::query_scalar(
            "UPDATE objects SET state = 'live', expires_at = NULL, updated_at = now(), version = version + 1 \
             WHERE id = $1 AND schema_id = $2 AND state = 'staged' AND deleted_at IS NULL RETURNING version",
        )
        .bind(table.table_id)
        .bind(table.schema_id)
        .fetch_optional(&mut **tx)
        .await?;
        if created.is_none() {
            return Err(conflict("the staged table expired or was committed"));
        }
    }
    let seq: Option<i64> = sqlx::query_scalar(
        "UPDATE tables SET metadata_location = $2, metadata_version = coalesce(metadata_version, 0) + 1, \
         stored_bytes = stored_bytes + $4, updated_at = now(), version = version + 1 \
         WHERE object_id = $1 AND metadata_location IS NOT DISTINCT FROM $3 AND NOT reconciling \
         RETURNING metadata_version",
    )
    .bind(table.table_id)
    .bind(&table.metadata_location)
    .bind(&table.base)
    .bind(table.added_bytes)
    .fetch_optional(&mut **tx)
    .await?;
    if let Some(seq) = seq {
        // Hook (g) again: the row is held now, so a branch cut since step 6 is committed and seen, and a later one
        // waits for this commit and cuts its file (`branches::store`).
        if !table.removed.is_empty() {
            let branches = pins(tx, table.table_id).await?;
            table.removed.check(&branches).map_err(IcebergError::from)?;
        }
        if table.reshaped {
            sqlx::query(
                "UPDATE certifications SET changed_since = now() WHERE object_id = $1 AND changed_since IS NULL",
            )
            .bind(table.table_id.to_string())
            .execute(&mut **tx)
            .await?;
        }
        return Ok(Swapped { seq, created });
    }
    let reconciling: Option<bool> =
        sqlx::query_scalar("SELECT reconciling FROM tables WHERE object_id = $1")
            .bind(table.table_id)
            .fetch_optional(&mut **tx)
            .await?;
    if reconciling == Some(true) {
        return Err(IcebergError::from(AdmissionRefusal::TableReconciling).into());
    }
    Err(conflict("the table was committed to meanwhile"))
}

/// Step 8 for one table: the `commit_log` row and the outbox event.
async fn log(tx: &mut TenantTx, commit: &Commit, table: &TableSwap, seq: i64) -> Result<(), Stop> {
    sqlx::query(
        "INSERT INTO commit_log (org_id, workspace_id, table_id, seq, write_id, final, metadata_location, \
         snapshot_id, committed_by, compute_member, support_id, committed_by_work, branch_id) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13)",
    )
    .bind(commit.org_id)
    .bind(commit.workspace_id)
    .bind(table.table_id)
    .bind(seq)
    .bind(table.write_id)
    .bind(table.last)
    .bind(&table.metadata_location)
    .bind(table.snapshot_id)
    .bind(commit.by.principal())
    .bind(&commit.compute_member)
    .bind(&commit.support_id)
    .bind(commit.by.work())
    .bind(commit.branch_id)
    .execute(&mut **tx)
    .await?;
    let id = Uuid::new_v4();
    let mut data = serde_json::json!({
        "table_id": table.table_id.to_string(),
        "schema_id": table.schema_id.to_string(),
        "snapshot_id": table.snapshot_id.map(|s| s.to_string()),
    });
    if let Some(branch) = commit.branch_id {
        data["branch_id"] = BranchId::from_uuid(branch).to_string().into();
    }
    outbox::append(
        tx,
        &NewEvent {
            id,
            kind: "table.committed".to_owned(),
            workspace_id: Some(commit.workspace_id),
            subject_type: "table".to_owned(),
            subject_id: table.table_id,
            seq,
            actor: commit.by.actor().to_string(),
            data: data.to_string(),
            schema: 1,
        },
    )
    .await?;
    Ok(())
}

/// Step 8's audit record for one table: `table.commit`, or `object.create` with the `object.created` event for
/// the commit that makes a staged table live.
async fn audit(
    tx: &mut TenantTx,
    commit: &Commit,
    table: &TableSwap,
    swapped: &Swapped,
) -> Result<(), Stop> {
    let subject = Subject::table_named(table.table_id, &table.full_name);
    let mut facts = vec![("metadata_version", swapped.seq.into())];
    if let Some(snapshot) = table.snapshot_id {
        facts.push(("snapshot_id", snapshot.to_string().into()));
    }
    if let Some(branch) = commit.branch_id {
        facts.push(("branch_id", BranchId::from_uuid(branch).to_string().into()));
    }
    let (act, version) = match swapped.created {
        Some(version) => (Act::CreateTable, version),
        None => (Act::CommitTable, swapped.seq),
    };
    trace::done_by(
        tx,
        commit.workspace_id,
        (&commit.by, &commit.sent, &commit.support_id),
        act,
        &subject,
        version,
        &facts,
    )
    .await?;
    Ok(())
}

/// The `table_commit_stats` row of one table whose head of `main` changed.
async fn record_stats(
    tx: &mut TenantTx,
    commit: &Commit,
    table_id: Uuid,
    seq: i64,
    stats: &CommitStats,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO table_commit_stats (org_id, workspace_id, table_id, seq, snapshot_id, moved, format_version, \
         operation, total_records, added_records, deleted_records, total_position_deletes, total_equality_deletes, \
         total_bytes, inconsistent, total_data_files, total_delete_files) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17)",
    )
    .bind(commit.org_id)
    .bind(commit.workspace_id)
    .bind(table_id)
    .bind(seq)
    .bind(stats.snapshot_id)
    .bind(stats.moved.map(Moved::as_str))
    .bind(stats.format_version)
    .bind(&stats.operation)
    .bind(stats.total_records)
    .bind(stats.added_records)
    .bind(stats.deleted_records)
    .bind(stats.total_position_deletes)
    .bind(stats.total_equality_deletes)
    .bind(stats.total_bytes)
    .bind(stats.inconsistent)
    .bind(stats.total_data_files)
    .bind(stats.total_delete_files)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Records each metadata file of a refused commit; `reason` is the error class, or the exception's name for a
/// refusal that has no class.
async fn record_refused(
    store: &Store,
    commit: &Commit,
    error: &IcebergError,
) -> Result<(), StoreError> {
    let reason = error.error_class().unwrap_or_else(|| error.kind());
    let mut tx = store.workspace(commit.org_id, commit.workspace_id).await?;
    for table in &commit.tables {
        sqlx::query(
            "INSERT INTO refused_commits (org_id, workspace_id, table_id, metadata_location, reason) \
             VALUES ($1, $2, $3, $4, $5) ON CONFLICT DO NOTHING",
        )
        .bind(commit.org_id)
        .bind(commit.workspace_id)
        .bind(table.table_id)
        .bind(&table.metadata_location)
        .bind(reason)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await
}
