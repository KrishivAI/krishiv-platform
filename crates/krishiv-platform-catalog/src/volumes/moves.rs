// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! A file's or a folder's move inside its volume (a platform rename or move): the rows'
//! paths change in one transaction, each with a `rename` version, and the copy worker moves the objects after it. A
//! file keeps its id, its token and its head, so a save begun before the move still commits, to the new path.
//!
//! A file goes by the caller's token. A folder goes by its set of files: the rows are read and their paths in the store
//! checked before the transaction, which moves nothing when the set or one of its files is no longer what was read.
//!
//! No store call runs inside a transaction. A Git working copy's folder is not checked here: no volume
//! holds one until the Git module does.

use std::collections::BTreeMap;
use std::sync::Arc;

use krishiv_platform_ext::storage::{Prefix, StorageBackend};
use krishiv_platform_store::{Store, StoreError, TenantTx};
use sqlx::{PgConnection, Row};
use tokio::task::JoinSet;
use uuid::Uuid;

use crate::volumes::commit_read::{self, CommitError, HeadRow, PathFind};
use crate::volumes::copy_worker::MAX_STAGED;
use crate::volumes::handles::{HandleError, give_way, key_at, path_taken};
use crate::volumes::{FilePath, VolumePathError, copy_loop};

/// The most files one folder move takes.
pub const MAX_FOLDER_FILES: usize = 1_000;
/// How many paths are read from the store side by side.
const READS: usize = 32;

/// What to move, and where.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Moving {
    /// One file, whose token the caller read.
    File {
        /// Its path.
        from: FilePath,
        /// Its new path.
        to: FilePath,
        /// Its token.
        if_version: Uuid,
    },
    /// Every file below a folder.
    Folder {
        /// The folder, without its last `/`.
        from: FilePath,
        /// Its new path, without the last `/`.
        to: FilePath,
    },
}

/// A move.
#[derive(Debug, Clone)]
pub struct Move {
    /// The volume.
    pub volume_id: Uuid,
    /// What, and where to.
    pub what: Moving,
    /// Who moves it.
    pub principal_id: Uuid,
}

/// What a move did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Moved {
    /// The files moved; none when a file is at its new path already.
    pub files: usize,
    /// The file, when one was named.
    pub file_id: Option<Uuid>,
}

/// Why a move was refused. Nothing has moved.
#[derive(Debug, thiserror::Error)]
pub enum MoveError {
    /// The new path is not one a volume holds; a folder's file may be the one it breaks for.
    #[error(transparent)]
    Path(#[from] VolumePathError),
    /// A folder into itself.
    #[error("the folder's new path is inside the folder")]
    IntoItself,
    /// More than [`MAX_FOLDER_FILES`] files below the folder.
    #[error("the folder has more than {MAX_FOLDER_FILES} files")]
    FolderTooLarge,
    /// The file is larger than one copy inside the store takes.
    #[error("the file {0:?} is too large to move")]
    TooLarge(String),
    /// Another file is at a new path.
    #[error("another file is at {0:?}")]
    Taken(String),
    /// The other refusals, [`HandleError::Absent`] and [`HandleError::Changed`] among them.
    #[error(transparent)]
    Commit(#[from] CommitError),
}

impl From<HandleError> for MoveError {
    fn from(e: HandleError) -> Self {
        Self::Commit(e.into())
    }
}

impl From<StoreError> for MoveError {
    fn from(e: StoreError) -> Self {
        Self::Commit(e.into())
    }
}

impl From<sqlx::Error> for MoveError {
    fn from(e: sqlx::Error) -> Self {
        Self::Commit(e.into())
    }
}

impl MoveError {
    /// The error class of the platform API (`None`: a plain `400`, `404` or `500`).
    #[must_use]
    pub const fn class(&self) -> Option<&'static str> {
        match self {
            Self::Path(e) => e.class(),
            Self::IntoItself => None,
            Self::FolderTooLarge => Some("KRISHIV_FOLDER_TOO_LARGE_TO_MOVE"),
            Self::TooLarge(_) => Some("KRISHIV_FILE_TOO_LARGE_TO_MOVE"),
            Self::Taken(_) => Some("KRISHIV_FILE_CHANGED"),
            Self::Commit(e) => e.class(),
        }
    }
}

/// A live file that moves, as first read.
struct Item {
    id: Uuid,
    path: String,
    to: FilePath,
    token: Uuid,
    size: Option<i64>,
    head: HeadRow,
}

/// Moves a file or a folder: the transaction is still open, so the route stores its answer with the change. Dropped,
/// nothing changes.
///
/// # Errors
/// [`MoveError`]: [`HandleError::Absent`] (no such volume, file, or file below the folder), [`HandleError::Changed`]
/// (another token, an outside write found and adopted, or a folder whose files changed meanwhile).
pub async fn move_open<B: StorageBackend + 'static>(
    store: &Store,
    org_id: Uuid,
    workspace_id: Uuid,
    backend: &Arc<B>,
    change: &Move,
) -> Result<(TenantTx, Moved), MoveError> {
    let (from, to) = match &change.what {
        Moving::File { from, to, .. } | Moving::Folder { from, to } => (from, to),
    };
    if !from.visible() {
        return Err(HandleError::Absent.into());
    }
    if !to.visible() {
        return Err(HandleError::PathReserved.into());
    }
    if let Moving::Folder { .. } = &change.what
        && format!("{}/", to.as_str()).starts_with(&format!("{}/", from.as_str()))
    {
        return Err(MoveError::IntoItself);
    }

    let mut tx = store.workspace(org_id, workspace_id).await?;
    let location = volume(&mut tx, change.volume_id, false).await?;
    let items = read(&mut tx, change, &location).await?;
    let one = match &change.what {
        Moving::File { if_version, .. } => {
            let item = items.first().ok_or(HandleError::Absent)?;
            if item.token != *if_version {
                return Err(HandleError::Changed.into());
            }
            if from == to {
                // Lock the row the token was checked against, so the answer reads the same file.
                recheck(&mut tx, change, &items).await?;
                let moved = Moved {
                    files: 0,
                    file_id: Some(item.id),
                };
                return Ok((tx, moved));
            }
            Some(item.id)
        }
        Moving::Folder { .. } => None,
    };
    tx.commit().await?;
    if let Some(large) = items.iter().find(|i| {
        i.size
            .is_some_and(|s| u64::try_from(s).unwrap_or(0) > MAX_STAGED)
    }) {
        return Err(MoveError::TooLarge(large.path.clone()));
    }

    let finds = read_paths(backend, &items).await?;
    if !finds.is_empty() {
        let mut tx = store.workspace(org_id, workspace_id).await?;
        let mut adopted = false;
        // In file id order, as every transaction over several files locks them.
        for (index, find) in &finds {
            if let Some(item) = items.get(*index) {
                adopted |= commit_read::adopt(&mut tx, item.id, &item.head, find).await?;
            }
        }
        tx.commit().await?;
        if adopted {
            return Err(HandleError::Changed.into());
        }
    }

    let mut tx = store.workspace(org_id, workspace_id).await?;
    volume(&mut tx, change.volume_id, true).await?;
    recheck(&mut tx, change, &items).await?;
    apply(&mut tx, change, &location, &items).await?;
    copy_loop::wake(&mut tx).await?;
    let moved = Moved {
        files: items.len(),
        file_id: one,
    };
    Ok((tx, moved))
}

/// The live volume's location; locked, a drop waits for the move or makes it find nothing.
async fn volume(conn: &mut PgConnection, volume_id: Uuid, lock: bool) -> Result<String, MoveError> {
    let live = "SELECT v.location FROM volumes v JOIN objects o \
                ON (o.org_id, o.workspace_id, o.id) = (v.org_id, v.workspace_id, v.object_id) \
                WHERE v.object_id = $1 AND o.deleted_at IS NULL";
    let locked = "SELECT v.location FROM volumes v JOIN objects o \
                  ON (o.org_id, o.workspace_id, o.id) = (v.org_id, v.workspace_id, v.object_id) \
                  WHERE v.object_id = $1 AND o.deleted_at IS NULL FOR SHARE OF o";
    Ok(sqlx::query_scalar(if lock { locked } else { live })
        .bind(volume_id)
        .fetch_optional(conn)
        .await?
        .ok_or(HandleError::Absent)?)
}

/// Both reads of the files a move takes, one text for a file and one for a folder: each names its whole range in the
/// path index, which is by bytes (`COLLATE "C"`) as the listing's, so no plan reads on to the end of the volume. A
/// folder's `$2` ends in `/`, and its `$3` is the same text with `0`, the byte after `/`, in its place.
macro_rules! moved_files {
    ($columns:literal, $range:literal, $end:literal) => {
        concat!(
            "SELECT ",
            $columns,
            " FROM volume_files \
              WHERE volume_id = $1 AND deleted_at IS NULL AND head_object IS NOT NULL AND ",
            $range,
            " ORDER BY id LIMIT $4",
            $end
        )
    };
    ($columns:literal, $end:literal, folder = $folder:expr) => {
        if $folder {
            moved_files!(
                $columns,
                "path COLLATE \"C\" >= $2 AND path COLLATE \"C\" < $3",
                $end
            )
        } else {
            moved_files!($columns, "path COLLATE \"C\" = $2 AND $3 <> ''", $end)
        }
    };
}

/// The end of a folder's range in the path index; for a file, a text the query does not compare with a path.
fn range_end(from: &str) -> String {
    format!("{}0", from.trim_end_matches('/'))
}

/// The file, or the folder's files in file id order, with their new paths checked.
async fn read(
    conn: &mut PgConnection,
    change: &Move,
    location: &str,
) -> Result<Vec<Item>, MoveError> {
    let (from, to, folder) = match &change.what {
        Moving::File { from, to, .. } => (from.as_str().to_owned(), to, false),
        Moving::Folder { from, to } => (format!("{}/", from.as_str()), to, true),
    };
    let rows = sqlx::query(moved_files!(
        "id, path, version_token, version_seq, copied_etag, head_object, size",
        "",
        folder = folder
    ))
    .bind(change.volume_id)
    .bind(&from)
    .bind(range_end(&from))
    .bind(i64::try_from(MAX_FOLDER_FILES + 1).unwrap_or(i64::MAX))
    .fetch_all(conn)
    .await?;
    if rows.is_empty() {
        return Err(HandleError::Absent.into());
    }
    if rows.len() > MAX_FOLDER_FILES {
        return Err(MoveError::FolderTooLarge);
    }
    let mut items = Vec::with_capacity(rows.len());
    for row in rows {
        let path: String = row.try_get("path")?;
        let to = match path.strip_prefix(&from) {
            Some(rest) if folder => FilePath::new(&format!("{}/{rest}", to.as_str()))?,
            _ => to.clone(),
        };
        // The key the copy worker will write: a path that fits but whose key does not would never finish.
        Prefix::key(&key_at(location, &to)).map_err(|e| VolumePathError::Invalid(e.to_string()))?;
        items.push(Item {
            id: row.try_get("id")?,
            token: row.try_get("version_token")?,
            size: row.try_get("size")?,
            head: HeadRow {
                staging_key: String::new(),
                path_key: key_at(location, &FilePath::new(&path)?),
                head_object: row.try_get("head_object")?,
                copied_etag: row.try_get("copied_etag")?,
                version_seq: row.try_get("version_seq")?,
            },
            path,
            to,
        });
    }
    Ok(items)
}

/// Read (ii) of every file whose head is at its path, [`READS`] side by side: the outside changes found, by item.
async fn read_paths<B: StorageBackend + 'static>(
    backend: &Arc<B>,
    items: &[Item],
) -> Result<BTreeMap<usize, PathFind>, MoveError> {
    let mut finds = BTreeMap::new();
    let mut reads = JoinSet::new();
    let mut left = items
        .iter()
        .enumerate()
        .filter(|(_, i)| i.head.compares_path());
    loop {
        while reads.len() < READS
            && let Some((index, item)) = left.next()
        {
            let (backend, head) = (Arc::clone(backend), item.head.clone());
            reads.spawn(
                async move { (index, commit_read::read_path(backend.as_ref(), &head).await) },
            );
        }
        match reads.join_next().await {
            None => return Ok(finds),
            Some(Ok((index, find))) => {
                let find = find?;
                if find != PathFind::Unchanged {
                    finds.insert(index, find);
                }
            }
            Some(Err(_)) => {
                return Err(StoreError::from(sqlx::Error::WorkerCrashed).into());
            }
        }
    }
}

/// Locks the rows in file id order and checks they are what was read: a file's token, a folder's whole set.
async fn recheck(conn: &mut PgConnection, change: &Move, items: &[Item]) -> Result<(), MoveError> {
    let (from, folder) = match &change.what {
        Moving::File { from, .. } => (from.as_str().to_owned(), false),
        Moving::Folder { from, .. } => (format!("{}/", from.as_str()), true),
    };
    let rows = sqlx::query(moved_files!(
        "id, version_token, version_seq, copied_etag",
        " FOR UPDATE",
        folder = folder
    ))
    .bind(change.volume_id)
    .bind(&from)
    .bind(range_end(&from))
    .bind(i64::try_from(MAX_FOLDER_FILES + 1).unwrap_or(i64::MAX))
    .fetch_all(conn)
    .await
    .map_err(contended)?;
    let mut same = rows.len() == items.len();
    for (row, item) in rows.iter().zip(items) {
        same &= row.try_get::<Uuid, _>("id")? == item.id
            && row.try_get::<Uuid, _>("version_token")? == item.token;
        // A copy that landed since changes `copied_etag` alone. A file's own token answers for it.
        same &= !folder
            || (row.try_get::<i64, _>("version_seq")? == item.head.version_seq
                && row.try_get::<Option<String>, _>("copied_etag")? == item.head.copied_etag);
    }
    if same {
        Ok(())
    } else {
        Err(HandleError::Changed.into())
    }
}

/// Gives every file its new path and its `rename` version.
async fn apply(
    conn: &mut PgConnection,
    change: &Move,
    location: &str,
    items: &[Item],
) -> Result<(), MoveError> {
    let targets: Vec<&str> = items.iter().map(|i| i.to.as_str()).collect();
    give_way(&mut *conn, change.volume_id, &targets)
        .await
        .map_err(contended)?;
    let taken: Option<String> = sqlx::query_scalar(
        "SELECT path FROM volume_files \
         WHERE volume_id = $1 AND path = ANY($2) AND deleted_at IS NULL AND id <> ALL($3) LIMIT 1",
    )
    .bind(change.volume_id)
    .bind(&targets)
    .bind(items.iter().map(|i| i.id).collect::<Vec<_>>())
    .fetch_optional(&mut *conn)
    .await?;
    if let Some(path) = taken {
        return Err(MoveError::Taken(path));
    }
    // A folder that moves up may pass over its own files (`a/b/` to `a/` with `a/b/x` and `a/b/b/x`). A file's new path
    // is then that of a shorter one, which leaves first; files of one length never meet.
    let mut by_length: BTreeMap<usize, Vec<&Item>> = BTreeMap::new();
    for item in items {
        by_length.entry(item.path.len()).or_default().push(item);
    }
    for group in by_length.values() {
        let ids: Vec<Uuid> = group.iter().map(|i| i.id).collect();
        let paths: Vec<&str> = group.iter().map(|i| i.to.as_str()).collect();
        sqlx::query(
            "UPDATE volume_files f SET path = n.path, version_seq = f.version_seq + 1, \
                    updated_at = clock_timestamp(), version = f.version + 1 \
             FROM unnest($1::uuid[], $2::text[]) AS n (id, path) WHERE f.id = n.id",
        )
        .bind(&ids)
        .bind(&paths)
        .execute(&mut *conn)
        .await
        .map_err(|e| {
            if path_taken(&e) {
                // Made since the check above: the constraint names no path.
                HandleError::Changed.into()
            } else {
                contended(e)
            }
        })?;
        // `clock_timestamp()` after the paths are taken: the copy worker orders the files that held one path by it.
        sqlx::query(
            "INSERT INTO file_versions (org_id, workspace_id, id, file_id, version_seq, kind, kept, state, store_key, \
                                        source_key, created_by, created_at) \
             SELECT f.org_id, f.workspace_id, n.id, f.id, f.version_seq, 'rename', false, 'pending', n.store_key, \
                    n.source_key, $5, clock_timestamp() \
             FROM unnest($1::uuid[], $2::uuid[], $3::text[], $4::text[]) AS n (file_id, id, store_key, source_key) \
             JOIN volume_files f ON f.id = n.file_id",
        )
        .bind(&ids)
        .bind(ids.iter().map(|_| Uuid::now_v7()).collect::<Vec<_>>())
        .bind(group.iter().map(|i| key_at(location, &i.to)).collect::<Vec<_>>())
        .bind(group.iter().map(|i| i.head.path_key.as_str()).collect::<Vec<_>>())
        .bind(change.principal_id)
        .execute(&mut *conn)
        .await?;
    }
    Ok(())
}

/// Two moves into one folder may each wait for a path the other took: the one the database ends has lost the race.
fn contended(error: sqlx::Error) -> MoveError {
    let deadlock = error
        .as_database_error()
        .is_some_and(|d| d.code().as_deref() == Some("40P01"));
    if deadlock {
        HandleError::Changed.into()
    } else {
        error.into()
    }
}
