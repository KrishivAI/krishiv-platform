// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! Step 1 of a `:purge` (`catalog.md` §10; topic T4 PR CR-1): in one transaction it ends the trash period of a row
//! and of **every** row in the trash under it, also those dropped before it on their own. From that commit no node
//! undrops any of them ([`PURGE_MARGIN`] is taken off `purge_after`, so a node whose clock is behind refuses too).
//! Nothing is deleted here: the sweeper ([`TrashPurge`](super::TrashPurge)) is the only delete path.
//!
//! The safety stop of `storage.md` §6.3 is kept **per workspace** for requested purges: a request counts its own
//! tree and the workspace's requested rows that still wait ([`STOP_OBJECTS`], [`STOP_BYTES`]), and the sweeper
//! holds a workspace above it ([`held_purges`]) without holding any other. While no
//! [`FolderPurge`](super::FolderPurge) is registered, requested rows with files wait and keep counting.

use jiff::Timestamp;
use krishiv_platform_store::StoreError;
use sqlx::PgConnection;
use uuid::Uuid;

use super::{Level, PURGE_MARGIN, ROWS_ONLY_KINDS, STOP_BYTES, STOP_OBJECTS, Trash};

/// Who asks for a purge. Whether the caller sees the row in the trash at all is the route's check, made first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Purger {
    /// The caller's principal.
    pub principal: Uuid,
    /// The caller is an admin of the workspace.
    pub admin: bool,
}

/// What a purge request took out of the trash for good.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Requested {
    /// The row itself and every row in the trash under it.
    pub rows: i64,
    /// The `stored_bytes` of the tables among them.
    pub bytes: i64,
}

/// Why a purge request is refused. Nothing is changed.
#[derive(Debug, thiserror::Error)]
pub enum PurgeRefused {
    /// No row in the trash with this id, or past its `purge_after`: `404`.
    #[error("not found")]
    NotFound,
    /// A row with files is in the tree and the caller is no workspace admin: `403`.
    #[error("only a workspace admin purges tables, volumes and other objects with files")]
    Files,
    /// Another principal owns a row of the tree and the caller is no workspace admin: `403`.
    #[error("only a workspace admin purges what another principal owns")]
    OthersRows,
    /// Above the safety stop with what already waits in the workspace: `409`.
    #[error(
        "{objects} tables or volumes and {bytes} bytes would wait to be purged in this workspace (limits \
         {STOP_OBJECTS}, {STOP_BYTES})"
    )]
    TooLarge {
        /// Objects with files: this request's and the workspace's waiting ones.
        objects: i64,
        /// Their `stored_bytes`.
        bytes: i64,
    },
    /// The store.
    #[error(transparent)]
    Store(#[from] StoreError),
}

impl From<sqlx::Error> for PurgeRefused {
    fn from(e: sqlx::Error) -> Self {
        Self::Store(StoreError::Database(e))
    }
}

/// A workspace whose requested purges the sweeper holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HeldPurges {
    /// The organization.
    pub org_id: Uuid,
    /// The workspace.
    pub workspace_id: Uuid,
    /// Its requested objects with files.
    pub objects: i64,
    /// Their `stored_bytes`.
    pub bytes: i64,
    /// The oldest request, in microseconds since the epoch.
    pub oldest: i64,
}

/// The root's lock for a row of `$table`: still in the trash and before its `purge_after` (`$1` now, `$2` the id).
macro_rules! root_sql {
    ($table:literal) => {
        concat!(
            "SELECT workspace_id, owner_id FROM ",
            $table,
            " WHERE id = $2 AND deleted_at IS NOT NULL AND purge_after > ",
            at!(),
            " FOR UPDATE"
        )
    };
}

/// Ends the period of `$table`'s rows `$2` at `$1`; a row whose period ended before that keeps its `purge_after`.
macro_rules! expire_sql {
    ($table:literal, $more:literal) => {
        concat!(
            "UPDATE ",
            $table,
            " SET purge_after = least(purge_after, ",
            at!(),
            "), updated_at = now(), version = version + 1",
            $more,
            " WHERE id = ANY($2) AND deleted_at IS NOT NULL"
        )
    };
}

impl Trash {
    /// Requests the purge of the securable `id` in the trash with everything in the trash under it, in the caller's
    /// transaction of its workspace: checks the rights and the safety stop for the whole tree, then ends its period.
    /// Locks from the top (the row, the schemas by id, the objects by id), then the workspace's purge lock.
    ///
    /// # Errors
    /// [`PurgeRefused`]; the caller rolls back.
    pub async fn request_purge(
        conn: &mut PgConnection,
        level: Level,
        id: Uuid,
        by: Purger,
        now: Timestamp,
    ) -> Result<Requested, PurgeRefused> {
        let root: Option<(Uuid, Uuid)> = sqlx::query_as(match level {
            Level::Catalog => root_sql!("catalogs"),
            Level::Schema => root_sql!("schemas"),
            Level::Object => root_sql!("objects"),
        })
        .bind(now.as_microsecond())
        .bind(id)
        .fetch_optional(&mut *conn)
        .await?;
        let (workspace, owner) = root.ok_or(PurgeRefused::NotFound)?;
        let mut owners = vec![owner];
        let schemas: Vec<Uuid> = match level {
            Level::Catalog => {
                let rows: Vec<(Uuid, Uuid)> = sqlx::query_as(
                    "SELECT id, owner_id FROM schemas WHERE catalog_id = $1 ORDER BY id FOR UPDATE",
                )
                .bind(id)
                .fetch_all(&mut *conn)
                .await?;
                owners.extend(rows.iter().map(|r| r.1));
                rows.into_iter().map(|r| r.0).collect()
            }
            Level::Schema => vec![id],
            Level::Object => Vec::new(),
        };
        let objects: Vec<(Uuid, Uuid, String)> = sqlx::query_as(
            "SELECT id, owner_id, kind FROM objects WHERE schema_id = ANY($1) OR id = $2 ORDER BY id FOR UPDATE",
        )
        .bind(&schemas)
        .bind(id)
        .fetch_all(&mut *conn)
        .await?;
        owners.extend(objects.iter().map(|o| o.1));
        let files = objects
            .iter()
            .any(|o| !ROWS_ONLY_KINDS.contains(&o.2.as_str()));
        if !by.admin {
            if files {
                return Err(PurgeRefused::Files);
            }
            if owners.iter().any(|o| *o != by.principal) {
                return Err(PurgeRefused::OthersRows);
            }
        }
        let ids: Vec<Uuid> = objects.iter().map(|o| o.0).collect();
        if files {
            // Two requests that pass the stop only together: the second counts after the first has committed. Every
            // row this transaction takes is locked by now, so the holder of this lock waits for no row.
            sqlx::query(
                "SELECT pg_advisory_xact_lock(hashtextextended('trash_purge:' || $1::text, 0))",
            )
            .bind(workspace)
            .execute(&mut *conn)
            .await?;
            let (count, bytes): (i64, i64) = sqlx::query_as(
                "SELECT count(*), coalesce(sum(t.stored_bytes), 0)::bigint FROM objects o LEFT JOIN tables t \
                   ON t.org_id = o.org_id AND t.workspace_id = o.workspace_id AND t.object_id = o.id \
                 WHERE o.workspace_id = $1 AND NOT o.kind = ANY($2) AND o.deleted_at IS NOT NULL \
                   AND (o.purge_requested_at IS NOT NULL OR o.id = ANY($3))",
            )
            .bind(workspace)
            .bind(&ROWS_ONLY_KINDS[..])
            .bind(&ids)
            .fetch_one(&mut *conn)
            .await?;
            if count > STOP_OBJECTS || bytes > STOP_BYTES {
                return Err(PurgeRefused::TooLarge {
                    objects: count,
                    bytes,
                });
            }
        }
        let bytes: i64 = sqlx::query_scalar(
            "SELECT coalesce(sum(stored_bytes), 0)::bigint FROM tables WHERE object_id = ANY($1)",
        )
        .bind(&ids)
        .fetch_one(&mut *conn)
        .await?;
        let ended = now
            .checked_sub(PURGE_MARGIN)
            .map_err(|e| StoreError::Refused(format!("trash purge: {e}")))?
            .as_microsecond();
        sqlx::query(expire_sql!(
            "objects",
            ", purge_requested_at = coalesce(purge_requested_at, \
              timestamptz 'epoch' + $3::bigint * interval '1 microsecond')"
        ))
        .bind(ended)
        .bind(&ids)
        .bind(now.as_microsecond())
        .execute(&mut *conn)
        .await?;
        sqlx::query(expire_sql!("schemas", ""))
            .bind(ended)
            .bind(&schemas)
            .execute(&mut *conn)
            .await?;
        if level == Level::Catalog {
            sqlx::query(expire_sql!("catalogs", ""))
                .bind(ended)
                .bind([id].as_slice())
                .execute(&mut *conn)
                .await?;
        }
        Ok(Requested {
            // `owners` has one entry a row; an object's own purge reads its row twice (the root, then the list).
            rows: i64::try_from(owners.len()).unwrap_or(i64::MAX)
                - i64::from(level == Level::Object),
            bytes,
        })
    }
}

/// The workspaces whose requested purges are above the safety stop, which the sweeper holds until they are under it.
/// [`Trash::request_purge`] never makes one, so a row here is a table that grew or a fault worth a look. Reads what
/// `conn`'s settings show: run it as the cross-organization role for the whole install.
///
/// # Errors
/// The store.
pub async fn held_purges(conn: &mut PgConnection) -> Result<Vec<HeldPurges>, StoreError> {
    let rows: Vec<(Uuid, Uuid, i64, i64, i64)> = sqlx::query_as(
        "SELECT o.org_id, o.workspace_id, count(*), coalesce(sum(t.stored_bytes), 0)::bigint, \
                (extract(epoch FROM min(o.purge_requested_at)) * 1000000)::bigint \
         FROM objects o LEFT JOIN tables t \
           ON t.org_id = o.org_id AND t.workspace_id = o.workspace_id AND t.object_id = o.id \
         WHERE o.deleted_at IS NOT NULL AND o.purge_requested_at IS NOT NULL AND NOT o.kind = ANY($1) \
         GROUP BY o.org_id, o.workspace_id \
         HAVING count(*) > $2 OR coalesce(sum(t.stored_bytes), 0) > $3 \
         ORDER BY o.org_id, o.workspace_id",
    )
    .bind(&ROWS_ONLY_KINDS[..])
    .bind(STOP_OBJECTS)
    .bind(STOP_BYTES)
    .fetch_all(conn)
    .await?;
    Ok(rows
        .into_iter()
        .map(
            |(org_id, workspace_id, objects, bytes, oldest)| HeldPurges {
                org_id,
                workspace_id,
                objects,
                bytes,
                oldest,
            },
        )
        .collect())
}
