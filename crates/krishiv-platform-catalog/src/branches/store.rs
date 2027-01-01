// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The branch rows a create cuts and a commit reads (store tables `branches` and `branch_tables`).
//!
//! **A create against a commit.** The create reads each table's metadata file and the swap of a commit moves
//! it, so one of the two waits for the other on the `tables` row:
//! - [`cut`] locks the rows of the tables in scope `FOR SHARE`, in id order (the swap's order), and reads them in a
//!   second statement: a swap that held a row has ended, and its new file is the one that is cut;
//! - the swap reads [`pins`] again once it holds the row, so a branch cut since the commit's facts were read is seen
//!   and hook (g) refuses the commit.
//!
//! Either way the base of every branch is a snapshot of its table's metadata. A commit waits for the create's
//! transaction, so the create does nothing after [`cut`] but commit: [`add`] (the name, the number of live branches,
//! the `branches` row) and the create's audit record and event come before it.
//!
//! A branch past its `expires_at` keeps its name and its place in the number until the sweep discards it.

use jiff::Timestamp;
use sqlx::postgres::PgRow;
use sqlx::{PgConnection, Row};
use uuid::Uuid;

use crate::api::trash_gate::Step;
use crate::api::wire::SecurableKind;
use crate::branches::{
    Branch, BranchBase, BranchName, BranchScope, BranchState, BranchTable, BranchedTable,
    MAX_LIVE_PER_WORKSPACE,
};
use crate::iceberg::commit::hooks::BranchPin;

/// Whether the table of `t` takes commits: it and what lies above it are not in the trash, its workspace is active.
macro_rules! takes_commits {
    () => {
        "EXISTS (SELECT 1 FROM objects o \
           JOIN schemas s ON s.org_id = o.org_id AND s.workspace_id = o.workspace_id AND s.id = o.schema_id \
           JOIN catalogs c ON c.org_id = s.org_id AND c.workspace_id = s.workspace_id AND c.id = s.catalog_id \
           WHERE o.org_id = t.org_id AND o.workspace_id = t.workspace_id AND o.id = t.table_id \
             AND o.state = 'live' AND o.deleted_at IS NULL AND s.deleted_at IS NULL AND c.deleted_at IS NULL)"
    };
}

/// The live branches that hold table `table_id`, by id, with their base on it.
///
/// # Errors
/// The store failed.
pub async fn pins(conn: &mut PgConnection, table_id: Uuid) -> Result<Vec<BranchPin>, sqlx::Error> {
    pins_of(conn, table_id, false).await
}

/// [`pins`], with the branches that are being discarded: snapshot expiry waits until their rows are gone.
///
/// # Errors
/// The store failed.
pub async fn all_pins(
    conn: &mut PgConnection,
    table_id: Uuid,
) -> Result<Vec<BranchPin>, sqlx::Error> {
    pins_of(conn, table_id, true).await
}

async fn pins_of(
    conn: &mut PgConnection,
    table_id: Uuid,
    discarding: bool,
) -> Result<Vec<BranchPin>, sqlx::Error> {
    let rows: Vec<(Uuid, String, bool, Option<i64>)> = sqlx::query_as(
        "SELECT b.id, b.name, t.base_resolved, t.base_snapshot_id FROM branch_tables t \
         JOIN branches b ON b.org_id = t.org_id AND b.workspace_id = t.workspace_id AND b.id = t.branch_id \
         WHERE t.table_id = $1 AND (b.state = 'live' OR $2) ORDER BY b.id",
    )
    .bind(table_id)
    .bind(discarding)
    .fetch_all(conn)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(branch_id, name, resolved, snapshot)| BranchPin {
            branch_id,
            name,
            base: base(resolved, snapshot),
        })
        .collect())
}

/// Writes the `branch_tables` rows of the new branch `branch_id`, whose `branches` row the caller has written in the
/// same transaction: one per live managed Iceberg table of the workspace, or the one `table`. Answers how many.
///
/// # Errors
/// The store failed.
pub async fn cut(
    conn: &mut PgConnection,
    branch_id: Uuid,
    table: Option<Uuid>,
) -> Result<u64, sqlx::Error> {
    let tables: Vec<Uuid> = sqlx::query_scalar(
        "SELECT t.object_id FROM tables t \
         JOIN objects o ON o.org_id = t.org_id AND o.workspace_id = t.workspace_id AND o.id = t.object_id \
         JOIN schemas s ON s.org_id = o.org_id AND s.workspace_id = o.workspace_id AND s.id = o.schema_id \
         JOIN catalogs c ON c.org_id = s.org_id AND c.workspace_id = s.workspace_id AND c.id = s.catalog_id \
         JOIN branches b ON b.org_id = t.org_id AND b.workspace_id = t.workspace_id AND b.id = $1 \
         WHERE t.managed AND t.format = 'iceberg' AND t.metadata_location IS NOT NULL \
           AND o.state = 'live' AND o.deleted_at IS NULL AND s.deleted_at IS NULL AND c.deleted_at IS NULL \
           AND ($2::uuid IS NULL OR t.object_id = $2) \
         ORDER BY t.object_id FOR SHARE OF t",
    )
    .bind(branch_id)
    .bind(table)
    .fetch_all(&mut *conn)
    .await?;
    // A statement of its own: it sees what the swaps it waited for have committed, their `commit_log` rows too. The
    // ids are enough here: the statement above checked each row and holds it.
    let made = sqlx::query(
        "INSERT INTO branch_tables (org_id, workspace_id, branch_id, table_id, base_metadata_location, \
                                    base_snapshot_id, base_resolved) \
         SELECT t.org_id, t.workspace_id, b.id, t.object_id, t.metadata_location, l.snapshot_id, l.found IS NOT NULL \
         FROM tables t \
         JOIN branches b ON b.org_id = t.org_id AND b.workspace_id = t.workspace_id AND b.id = $1 \
         LEFT JOIN LATERAL ( \
             SELECT true AS found, c.snapshot_id FROM commit_log c \
             WHERE c.org_id = t.org_id AND c.workspace_id = t.workspace_id AND c.table_id = t.object_id \
               AND c.metadata_location = t.metadata_location \
             ORDER BY c.seq DESC LIMIT 1) l ON true \
         WHERE t.object_id = ANY($2)",
    )
    .bind(branch_id)
    .bind(&tables)
    .execute(conn)
    .await?;
    Ok(made.rows_affected())
}

/// What branch `branch_id` holds of table `table_id`; `None` when the table is not in the branch. It says nothing of
/// whether the branch is live.
///
/// # Errors
/// The store failed.
pub async fn on_table(
    conn: &mut PgConnection,
    branch_id: Uuid,
    table_id: Uuid,
) -> Result<Option<BranchTable>, sqlx::Error> {
    let row: Option<(String, bool, Option<i64>)> = sqlx::query_as(
        "SELECT base_metadata_location, base_resolved, base_snapshot_id FROM branch_tables \
         WHERE branch_id = $1 AND table_id = $2",
    )
    .bind(branch_id)
    .bind(table_id)
    .fetch_optional(conn)
    .await?;
    Ok(
        row.map(|(base_metadata_location, resolved, snapshot)| BranchTable {
            branch_id,
            table_id,
            base_metadata_location,
            base: base(resolved, snapshot),
        }),
    )
}

/// Writes the base snapshot read from the branch's base file; the first one stays. From here on only that snapshot of the
/// table is pinned.
///
/// # Errors
/// The store failed.
pub async fn resolve_base(
    conn: &mut PgConnection,
    held: &BranchTable,
    snapshot_id: Option<i64>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE branch_tables SET base_snapshot_id = $3, base_resolved = true \
         WHERE branch_id = $1 AND table_id = $2 AND NOT base_resolved",
    )
    .bind(held.branch_id)
    .bind(held.table_id)
    .bind(snapshot_id)
    .execute(conn)
    .await?;
    Ok(())
}

/// A table of a live branch whose base is not read yet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnreadBase {
    /// Its organization.
    pub org_id: Uuid,
    /// Its workspace.
    pub workspace_id: Uuid,
    /// What the branch holds of the table.
    pub held: BranchTable,
}

/// The tables outside the trash whose base a live branch has not read yet, in active workspaces, in the order of the
/// branches' and tables' ids, at most `limit`, after `after` (a branch and its table). `conn` is the cross-organization
/// role's.
///
/// # Errors
/// The store failed.
pub async fn unread_bases(
    conn: &mut PgConnection,
    after: Option<(Uuid, Uuid)>,
    limit: i64,
) -> Result<Vec<UnreadBase>, sqlx::Error> {
    let rows: Vec<(Uuid, Uuid, Uuid, Uuid, String)> = sqlx::query_as(concat!(
        "SELECT t.org_id, t.workspace_id, t.branch_id, t.table_id, t.base_metadata_location FROM branch_tables t \
         JOIN branches b ON b.org_id = t.org_id AND b.workspace_id = t.workspace_id AND b.id = t.branch_id \
         JOIN workspaces w ON w.org_id = t.org_id AND w.id = t.workspace_id \
         WHERE NOT t.base_resolved AND b.state = 'live' AND w.state = 'active' AND w.deleted_at IS NULL \
           AND ($1::uuid IS NULL OR (t.branch_id, t.table_id) > ($1::uuid, $2::uuid)) AND ",
        takes_commits!(),
        " ORDER BY t.branch_id, t.table_id LIMIT $3"
    ))
    .bind(after.map(|a| a.0))
    .bind(after.map(|a| a.1))
    .bind(limit)
    .fetch_all(conn)
    .await?;
    Ok(rows
        .into_iter()
        .map(
            |(org_id, workspace_id, branch_id, table_id, base_metadata_location)| UnreadBase {
                org_id,
                workspace_id,
                held: BranchTable {
                    branch_id,
                    table_id,
                    base_metadata_location,
                    base: BranchBase::Unresolved,
                },
            },
        )
        .collect())
}

/// A table that a branch wrote which does not hold it any more.
#[derive(Debug, Clone, Copy, PartialEq, Eq, sqlx::FromRow)]
pub struct WrittenTable {
    /// Its organization.
    pub org_id: Uuid,
    /// Its workspace.
    pub workspace_id: Uuid,
    /// The table.
    pub table_id: Uuid,
}

/// The tables outside the trash, in active workspaces, that `commit_log` says a branch wrote which does not hold
/// them any more: only a commit through a branch makes its ref, and every one is in the log. In id order after
/// `after`, at most `limit`. `conn` is the cross-organization role's.
///
/// # Errors
/// The store failed.
pub async fn once_written(
    conn: &mut PgConnection,
    after: Option<Uuid>,
    limit: i64,
) -> Result<Vec<WrittenTable>, sqlx::Error> {
    sqlx::query_as(concat!(
        "SELECT DISTINCT t.org_id, t.workspace_id, t.table_id FROM commit_log t \
         JOIN workspaces w ON w.org_id = t.org_id AND w.id = t.workspace_id \
         WHERE t.branch_id IS NOT NULL AND w.state = 'active' AND w.deleted_at IS NULL \
           AND ($1::uuid IS NULL OR t.table_id > $1) \
           AND NOT EXISTS (SELECT 1 FROM branch_tables h WHERE h.org_id = t.org_id \
                 AND h.workspace_id = t.workspace_id AND h.branch_id = t.branch_id AND h.table_id = t.table_id) AND ",
        takes_commits!(),
        " ORDER BY t.table_id LIMIT $2"
    ))
    .bind(after)
    .bind(limit)
    .fetch_all(conn)
    .await
}

/// Those of `branches` (the ids in a table's refs, as text) that do not hold the table `table_id`. Empty when the table
/// no longer points at `read`, the metadata file the refs are from: a branch's row goes only after its ref, so a row
/// that went since then proves nothing.
///
/// # Errors
/// The store failed.
pub async fn not_holding(
    conn: &mut PgConnection,
    table_id: Uuid,
    read: &str,
    branches: &[String],
) -> Result<Vec<String>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT r.id FROM unnest($3::text[]) AS r (id) \
         WHERE EXISTS (SELECT 1 FROM tables WHERE object_id = $1 AND metadata_location = $2) \
           AND NOT EXISTS (SELECT 1 FROM branch_tables h WHERE h.table_id = $1 AND h.branch_id::text = r.id) \
         ORDER BY r.id",
    )
    .bind(table_id)
    .bind(read)
    .bind(branches)
    .fetch_all(conn)
    .await
}

/// A base as its two columns hold it.
fn base(resolved: bool, snapshot: Option<i64>) -> BranchBase {
    match (resolved, snapshot) {
        (false, _) => BranchBase::Unresolved,
        (true, None) => BranchBase::Empty,
        (true, Some(id)) => BranchBase::At(id),
    }
}

/// Whether the table `table_id` is of the kind a branch holds: managed, Iceberg, with a metadata file. It says nothing
/// of whether the table is live.
///
/// # Errors
/// The store failed.
pub async fn holds(conn: &mut PgConnection, table_id: Uuid) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM tables \
         WHERE object_id = $1 AND managed AND format = 'iceberg' AND metadata_location IS NOT NULL)",
    )
    .bind(table_id)
    .fetch_one(conn)
    .await
}

/// A branch to make.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewBranch {
    /// Its id.
    pub id: Uuid,
    /// Its name.
    pub name: BranchName,
    /// What it covers.
    pub scope: BranchScope,
    /// Who makes it.
    pub created_by: Uuid,
    /// The create's time.
    pub now: Timestamp,
    /// When it ends ([`crate::branches::ends_at`]).
    pub expires_at: Timestamp,
}

/// Why [`add`] made no branch. Nothing was written; only `Store` may leave the transaction aborted.
#[derive(Debug, thiserror::Error)]
pub enum AddError {
    /// A live branch of the workspace has the name (`KRISHIV_BRANCH_EXISTS`).
    #[error("a branch of this name exists")]
    Exists,
    /// The workspace has [`MAX_LIVE_PER_WORKSPACE`] live branches (`KRISHIV_TOO_MANY_BRANCHES`).
    #[error("the workspace has {MAX_LIVE_PER_WORKSPACE} live branches, the most it can have")]
    TooMany,
    /// The table of a table branch is not a live managed Iceberg table.
    #[error("no such table")]
    NoSuchTable,
    /// The store failed.
    #[error(transparent)]
    Store(#[from] sqlx::Error),
}

/// Writes the `branches` row of `new`. The caller writes the create's audit record and event next, then calls
/// [`cut`] and commits. A table branch whose `cut` made no row lost its table meanwhile: the caller rolls back and
/// answers as for [`AddError::NoSuchTable`].
///
/// The creates of one workspace run one after another (an advisory lock), so their number is exact. No commit takes
/// that lock.
///
/// # Errors
/// [`AddError`].
pub async fn add(
    conn: &mut PgConnection,
    org_id: Uuid,
    workspace_id: Uuid,
    new: &NewBranch,
) -> Result<(), AddError> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('branches:' || $1::text, 0))")
        .bind(workspace_id)
        .execute(&mut *conn)
        .await?;
    let table = match new.scope {
        BranchScope::Workspace => None,
        BranchScope::Table { table_id } => Some(table_id),
    };
    if let Some(table) = table {
        let found: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM tables t \
             JOIN objects o ON o.org_id = t.org_id AND o.workspace_id = t.workspace_id AND o.id = t.object_id \
             JOIN schemas s ON s.org_id = o.org_id AND s.workspace_id = o.workspace_id AND s.id = o.schema_id \
             JOIN catalogs c ON c.org_id = s.org_id AND c.workspace_id = s.workspace_id AND c.id = s.catalog_id \
             WHERE t.object_id = $1 AND t.managed AND t.format = 'iceberg' AND t.metadata_location IS NOT NULL \
               AND o.state = 'live' AND o.deleted_at IS NULL AND s.deleted_at IS NULL AND c.deleted_at IS NULL)",
        )
        .bind(table)
        .fetch_one(&mut *conn)
        .await?;
        if !found {
            return Err(AddError::NoSuchTable);
        }
    }
    // The name first: at the limit, a create that repeats a name is told of the name.
    let (taken, live): (bool, i64) = sqlx::query_as(
        "SELECT coalesce(bool_or(name_key = $1), false), count(*) FROM branches WHERE state = 'live'",
    )
    .bind(new.name.key())
    .fetch_one(&mut *conn)
    .await?;
    if taken {
        return Err(AddError::Exists);
    }
    if live >= i64::from(MAX_LIVE_PER_WORKSPACE) {
        return Err(AddError::TooMany);
    }
    sqlx::query(
        "INSERT INTO branches (org_id, workspace_id, id, name, name_key, scope, table_id, created_by, \
                               created_at, expires_at) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, \
                 timestamptz 'epoch' + $9::bigint * interval '1 microsecond', \
                 timestamptz 'epoch' + $10::bigint * interval '1 microsecond')",
    )
    .bind(org_id)
    .bind(workspace_id)
    .bind(new.id)
    .bind(new.name.as_str())
    .bind(new.name.key())
    .bind(if table.is_some() { "table" } else { "workspace" })
    .bind(table)
    .bind(new.created_by)
    .bind(new.now.as_microsecond())
    .bind(new.expires_at.as_microsecond())
    .execute(conn)
    .await?;
    Ok(())
}

/// The columns of [`Branch`], for [`branch`].
macro_rules! branches_where {
    ($rest:literal) => {
        concat!(
            "SELECT b.id, b.workspace_id, b.name, b.table_id, b.state, b.created_by, \
                    (extract(epoch FROM b.created_at) * 1000000)::bigint AS created_us, \
                    (extract(epoch FROM b.expires_at) * 1000000)::bigint AS expires_us, \
                    c.name AS catalog_name, s.name AS schema_name, o.name AS table_name, \
                    c.id AS c_id, c.owner_id AS c_owner, s.id AS s_id, s.owner_id AS s_owner, o.owner_id AS o_owner, \
                    (o.deleted_at IS NULL AND s.deleted_at IS NULL AND c.deleted_at IS NULL) AS table_live \
             FROM branches b \
             LEFT JOIN objects o ON o.org_id = b.org_id AND o.workspace_id = b.workspace_id AND o.id = b.table_id \
             LEFT JOIN schemas s ON s.org_id = o.org_id AND s.workspace_id = o.workspace_id AND s.id = o.schema_id \
             LEFT JOIN catalogs c ON c.org_id = s.org_id AND c.workspace_id = s.workspace_id AND c.id = s.catalog_id ",
            $rest
        )
    };
}

/// The branch `key` names: its id in any state, or a live branch's name in any case.
///
/// # Errors
/// The store failed, or the row is not one the migration allows.
pub async fn find(conn: &mut PgConnection, key: &BranchKey) -> Result<Option<Branch>, sqlx::Error> {
    let row = match key {
        BranchKey::Id(id) => {
            sqlx::query(branches_where!("WHERE b.id = $1"))
                .bind(id)
                .fetch_optional(conn)
                .await?
        }
        BranchKey::Name(name) => {
            sqlx::query(branches_where!(
                "WHERE b.name_key = $1 AND b.state = 'live'"
            ))
            .bind(name.key())
            .fetch_optional(conn)
            .await?
        }
    };
    row.as_ref().map(branch).transpose()
}

/// How a path names a branch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BranchKey {
    /// By its id.
    Id(Uuid),
    /// By the name of a live branch.
    Name(BranchName),
}

/// Up to `limit` branches of the workspace, live and discarding, in id order after `after`. With `table`, only those
/// that hold it: its own branches and the workspace branches cut while it was there.
///
/// # Errors
/// The store failed, or a row is not one the migration allows.
pub async fn page(
    conn: &mut PgConnection,
    table: Option<Uuid>,
    after: Option<Uuid>,
    limit: u32,
) -> Result<Vec<Branch>, sqlx::Error> {
    sqlx::query(branches_where!(
        "WHERE ($1::uuid IS NULL OR b.id > $1) \
           AND ($2::uuid IS NULL OR EXISTS ( \
               SELECT 1 FROM branch_tables t WHERE t.org_id = b.org_id AND t.workspace_id = b.workspace_id \
                 AND t.branch_id = b.id AND t.table_id = $2)) \
         ORDER BY b.id LIMIT $3"
    ))
    .bind(after)
    .bind(table)
    .bind(i64::from(limit))
    .fetch_all(conn)
    .await?
    .iter()
    .map(branch)
    .collect()
}

/// Locks branch `id`, live or discarding, for the rest of the transaction; `false` when there is none. So
/// nobody else ends or removes the branch, or makes its discard's operation, until the transaction ends.
///
/// # Errors
/// The store failed, or the row's lock was not had in the transaction's `lock_timeout`.
pub async fn lock(conn: &mut PgConnection, id: Uuid) -> Result<bool, sqlx::Error> {
    let held: Option<Uuid> = sqlx::query_scalar("SELECT id FROM branches WHERE id = $1 FOR UPDATE")
        .bind(id)
        .fetch_optional(conn)
        .await?;
    Ok(held.is_some())
}

/// Marks branch `id` discarding at `now`. Its row is locked first, so a commit through the branch has landed or is
/// refused after it. Answers `false` when no live branch has the id: a second discard changes nothing.
///
/// # Errors
/// The store failed.
pub async fn discard(
    conn: &mut PgConnection,
    id: Uuid,
    now: Timestamp,
) -> Result<bool, sqlx::Error> {
    let done = sqlx::query(
        "UPDATE branches SET state = 'discarding', \
             discarded_at = timestamptz 'epoch' + $2::bigint * interval '1 microsecond' \
         WHERE id = $1 AND state = 'live'",
    )
    .bind(id)
    .bind(now.as_microsecond())
    .execute(conn)
    .await?;
    Ok(done.rows_affected() == 1)
}

/// A live branch whose `expires_at` has come.
#[derive(Debug, Clone, Copy, PartialEq, Eq, sqlx::FromRow)]
pub struct Expired {
    /// Its organization.
    pub org_id: Uuid,
    /// Its workspace.
    pub workspace_id: Uuid,
    /// Its id.
    pub id: Uuid,
    /// Its `expires_at`, in microseconds since the epoch.
    pub expires_us: i64,
}

/// The live branches whose `expires_at` has come at `now`, the oldest first, at most `limit`, after the branch
/// `after` in that order. It reads every workspace, so `conn` is the cross-organization role's.
///
/// # Errors
/// The store failed.
pub async fn expired(
    conn: &mut PgConnection,
    now: Timestamp,
    after: Option<&Expired>,
    limit: i64,
) -> Result<Vec<Expired>, sqlx::Error> {
    sqlx::query_as(
        "SELECT org_id, workspace_id, id, (extract(epoch FROM expires_at) * 1000000)::bigint AS expires_us \
         FROM branches \
         WHERE state = 'live' AND expires_at <= timestamptz 'epoch' + $1::bigint * interval '1 microsecond' \
           AND ($2::bigint IS NULL \
                OR (expires_at, id) > (timestamptz 'epoch' + $2::bigint * interval '1 microsecond', $3::uuid)) \
         ORDER BY expires_at, id LIMIT $4",
    )
    .bind(now.as_microsecond())
    .bind(after.map(|a| a.expires_us))
    .bind(after.map(|a| a.id))
    .bind(limit)
    .fetch_all(conn)
    .await
}

/// [`discard`] of a branch whose `expires_at` has come at `now`. It waits for nobody: it answers `false` also when
/// another transaction holds the branch's row, `FOR SHARE` too, as a commit through the branch does.
///
/// # Errors
/// The store failed.
pub async fn discard_expired(
    conn: &mut PgConnection,
    id: Uuid,
    now: Timestamp,
) -> Result<bool, sqlx::Error> {
    let free: Option<Uuid> = sqlx::query_scalar(
        "SELECT id FROM branches WHERE id = $1 AND state = 'live' \
           AND expires_at <= timestamptz 'epoch' + $2::bigint * interval '1 microsecond' \
         FOR UPDATE SKIP LOCKED",
    )
    .bind(id)
    .bind(now.as_microsecond())
    .fetch_optional(&mut *conn)
    .await?;
    match free {
        Some(id) => discard(conn, id, now).await,
        None => Ok(false),
    }
}

/// The operation of a discard of branch `id` that has not ended, if any.
///
/// # Errors
/// The store failed.
pub async fn open_discard(conn: &mut PgConnection, id: Uuid) -> Result<Option<Uuid>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT id FROM operations WHERE kind = 'branch.discard' AND target_type = 'branch' AND target_id = $1 \
         AND state IN ('pending', 'running') ORDER BY id LIMIT 1",
    )
    .bind(id)
    .fetch_optional(conn)
    .await
}

/// A table that a discarded branch still holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, sqlx::FromRow)]
pub struct HeldTable {
    /// Its organization.
    pub org_id: Uuid,
    /// Its workspace.
    pub workspace_id: Uuid,
    /// The branch.
    pub branch_id: Uuid,
    /// The table.
    pub table_id: Uuid,
    /// When the branch was discarded, in microseconds since the epoch.
    pub discarded_us: i64,
}

/// The tables outside the trash that discarded branches of active workspaces hold, the branch discarded first before
/// the others, at most `limit`, after `after` in that order. It reads every workspace, so `conn` is the
/// cross-organization role's.
///
/// # Errors
/// The store failed.
pub async fn held_tables(
    conn: &mut PgConnection,
    after: Option<&HeldTable>,
    limit: i64,
) -> Result<Vec<HeldTable>, sqlx::Error> {
    sqlx::query_as(concat!(
        "SELECT t.org_id, t.workspace_id, t.branch_id, t.table_id, \
                (extract(epoch FROM b.discarded_at) * 1000000)::bigint AS discarded_us \
         FROM branches b \
         JOIN workspaces w ON w.org_id = b.org_id AND w.id = b.workspace_id \
         JOIN branch_tables t ON t.org_id = b.org_id AND t.workspace_id = b.workspace_id AND t.branch_id = b.id \
         WHERE b.state = 'discarding' AND w.state = 'active' AND w.deleted_at IS NULL \
           AND ($1::bigint IS NULL OR (b.discarded_at, b.id, t.table_id) \
                > (timestamptz 'epoch' + $1::bigint * interval '1 microsecond', $2::uuid, $3::uuid)) AND ",
        takes_commits!(),
        " ORDER BY b.discarded_at, b.id, t.table_id LIMIT $4"
    ))
    .bind(after.map(|a| a.discarded_us))
    .bind(after.map(|a| a.branch_id))
    .bind(after.map(|a| a.table_id))
    .bind(limit)
    .fetch_all(conn)
    .await
}

/// Removes the branch's row of a table, when the branch is discarded and the table still points at `without`, the
/// metadata file that was read without the branch's ref. No commit brings the ref back, so `false` (a commit came
/// between) only means that the file read was an older one.
///
/// # Errors
/// The store failed.
pub async fn release(
    conn: &mut PgConnection,
    held: &HeldTable,
    without: Option<&str>,
) -> Result<bool, sqlx::Error> {
    let done = sqlx::query(
        "DELETE FROM branch_tables h USING tables t, branches b \
         WHERE h.branch_id = $1 AND h.table_id = $2 \
           AND t.org_id = h.org_id AND t.workspace_id = h.workspace_id AND t.object_id = h.table_id \
           AND t.metadata_location IS NOT DISTINCT FROM $3 \
           AND b.org_id = h.org_id AND b.workspace_id = h.workspace_id AND b.id = h.branch_id \
           AND b.state = 'discarding'",
    )
    .bind(held.branch_id)
    .bind(held.table_id)
    .bind(without)
    .execute(conn)
    .await?;
    Ok(done.rows_affected() == 1)
}

/// A branch with work left at its end.
#[derive(Debug, Clone, Copy, PartialEq, Eq, sqlx::FromRow)]
pub struct Ended {
    /// Its organization.
    pub org_id: Uuid,
    /// Its workspace.
    pub workspace_id: Uuid,
    /// Its id.
    pub id: Uuid,
}

/// The branches of active workspaces to end, in id order after `after`, at most `limit`: discarded ones that no table
/// holds; those that only tables in the trash hold, while their discard's operation is open; and those that a purge
/// took, while it is open. `conn` is the cross-organization role's.
///
/// # Errors
/// The store failed.
pub async fn ended(
    conn: &mut PgConnection,
    after: Option<Uuid>,
    limit: i64,
) -> Result<Vec<Ended>, sqlx::Error> {
    sqlx::query_as(concat!(
        "WITH open AS MATERIALIZED (SELECT org_id, workspace_id, target_id AS id FROM operations \
                WHERE kind = 'branch.discard' AND state IN ('pending', 'running') AND target_type = 'branch'), \
         due AS (SELECT b.org_id, b.workspace_id, b.id FROM branches b WHERE b.state = 'discarding' \
                AND NOT EXISTS (SELECT 1 FROM branch_tables t WHERE t.org_id = b.org_id \
                      AND t.workspace_id = b.workspace_id AND t.branch_id = b.id AND ",
        takes_commits!(),
        ") AND (NOT EXISTS (SELECT 1 FROM branch_tables t WHERE t.org_id = b.org_id \
                      AND t.workspace_id = b.workspace_id AND t.branch_id = b.id) \
                     OR (b.org_id, b.workspace_id, b.id) IN (SELECT org_id, workspace_id, id FROM open)) \
              UNION \
              SELECT p.org_id, p.workspace_id, p.id FROM open p WHERE NOT EXISTS (SELECT 1 FROM branches b \
                WHERE b.org_id = p.org_id AND b.workspace_id = p.workspace_id AND b.id = p.id)) \
         SELECT due.org_id, due.workspace_id, due.id FROM due \
         JOIN workspaces w ON w.org_id = due.org_id AND w.id = due.workspace_id \
         WHERE w.state = 'active' AND w.deleted_at IS NULL AND ($1::uuid IS NULL OR due.id > $1) \
         ORDER BY due.id LIMIT $2"
    ))
    .bind(after)
    .bind(limit)
    .fetch_all(conn)
    .await
}

/// How many tables hold branch `id`, and how many of them are outside the trash.
///
/// # Errors
/// The store failed.
pub async fn held(conn: &mut PgConnection, id: Uuid) -> Result<(i64, i64), sqlx::Error> {
    sqlx::query_as(concat!(
        "SELECT count(*), count(*) FILTER (WHERE ",
        takes_commits!(),
        ") FROM branch_tables t WHERE t.branch_id = $1"
    ))
    .bind(id)
    .fetch_one(conn)
    .await
}

/// Removes the discarded branch `id`. The caller holds its row ([`lock`]) and has seen that no table holds it.
///
/// # Errors
/// The store failed.
pub async fn remove(conn: &mut PgConnection, id: Uuid) -> Result<(), sqlx::Error> {
    sqlx::query("DELETE FROM branches WHERE id = $1 AND state = 'discarding'")
        .bind(id)
        .execute(conn)
        .await?;
    Ok(())
}

/// Sets what the operation of a discard tells of itself.
///
/// # Errors
/// The store failed.
pub async fn progress(
    conn: &mut PgConnection,
    operation: Uuid,
    told: &serde_json::Value,
) -> Result<(), sqlx::Error> {
    sqlx::query("UPDATE operations SET progress = $2::text::jsonb WHERE id = $1")
        .bind(operation)
        .bind(told.to_string())
        .execute(conn)
        .await?;
    Ok(())
}

fn branch(row: &PgRow) -> Result<Branch, sqlx::Error> {
    let bad = |what: String| sqlx::Error::Decode(what.into());
    let time = |column: &str| -> Result<Timestamp, sqlx::Error> {
        Timestamp::from_microsecond(row.try_get(column)?).map_err(|e| bad(e.to_string()))
    };
    let name: String = row.try_get("name")?;
    let state: String = row.try_get("state")?;
    let table_id: Option<Uuid> = row.try_get("table_id")?;
    Ok(Branch {
        id: row.try_get("id")?,
        workspace_id: row.try_get("workspace_id")?,
        name: BranchName::stored(&name).map_err(|e| bad(format!("branches.name: {e}")))?,
        scope: match table_id {
            Some(table_id) => BranchScope::Table { table_id },
            None => BranchScope::Workspace,
        },
        state: match state.as_str() {
            "live" => BranchState::Live,
            "discarding" => BranchState::Discarding,
            other => return Err(bad(format!("branches.state `{other}`"))),
        },
        created_by: row.try_get("created_by")?,
        created_at: time("created_us")?,
        expires_at: time("expires_us")?,
        table: table_id.map(|id| branched(row, id)).transpose()?,
    })
}

/// The table of a table branch: its rows exist as long as the branch does (foreign key).
fn branched(row: &PgRow, table_id: Uuid) -> Result<BranchedTable, sqlx::Error> {
    let step = |kind, id, owner: &str| -> Result<Step, sqlx::Error> {
        Ok(Step {
            kind,
            id,
            owner: row.try_get(owner)?,
        })
    };
    Ok(BranchedTable {
        names: [
            row.try_get("catalog_name")?,
            row.try_get("schema_name")?,
            row.try_get("table_name")?,
        ],
        path: vec![
            step(SecurableKind::Catalog, row.try_get("c_id")?, "c_owner")?,
            step(SecurableKind::Schema, row.try_get("s_id")?, "s_owner")?,
            step(SecurableKind::Table, table_id, "o_owner")?,
        ],
        live: row.try_get("table_live")?,
    })
}
