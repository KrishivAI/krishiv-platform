// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The deletion of the files a purged table or volume leaves (`catalog.md` section 5.1a "Trash"), and the sweep of
//! the temporary files a stopped copy leaves in the managed storage root.
//!
//! [`FolderPurges`] is the trash's folder purge. It deletes only what is Krishiv's: the folder of a managed table,
//! below the storage root (a folder, or a place in the install's object store), and the folder of a managed volume, in
//! the object store and below the storage root's folder (an install that got its object store later has volumes from
//! before it there). An external table or volume loses its row and none of its files.
//!
//! It also empties, for the purge of a deleted workspace, the one folder of a workspace that belongs to no object:
//! [`pipelines_folder`], where its pipelines keep their state. Never the workspace's folder itself: a file below it that
//! no row knows is not this purge's to delete.
//!
//! **What it refuses.** A stored location is used only when it is the object's own folder: below
//! `o/<organization>/w/<workspace>/` and ending in the object's id. Below the storage root it deletes nothing, and
//! takes nothing for deleted, while the root is not the folder `serve` started with: a disk that is not mounted
//! looks like a folder with no files in it. What cannot be deleted stays in the trash, is logged once per cause
//! (without a path or key) and is tried again at the purge's next run.
//!
//! **What it does not do.**
//! - A table keeps the location it was made with. After a change of the storage root the tables dropped from the old
//!   one stay in the trash, until the root is the old one again.
//! - An object store has no identity to check: a listing that finds nothing is an empty folder. That the storage
//!   root lies in the object store's bucket is checked when `serve` starts.
//! - An object whose key is no [`Prefix`] (over 512 bytes, or an empty, `.` or `..` part) cannot be deleted through
//!   [`StorageBackend`]. The others go, and the table or volume stays in the trash until someone removes it.
//! - Folder markers (empty objects whose key ends in `/`) are not listed, so they stay in the bucket.
//! - The temporary files are those of copies into a folder. A root in a bucket has none, so nothing sweeps it.

use std::collections::HashMap;
use std::fmt;
use std::future::Future;
use std::path::Path;
use std::pin::pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use jiff::{SignedDuration, Timestamp};
use krishiv_platform_catalog::trash::{FolderPurge, Purged};
use krishiv_platform_ext::storage::folder::FolderBackend;
use krishiv_platform_ext::storage::{Prefix, StorageBackend, StorageError};
use krishiv_platform_store::queue::housekeeping::{BoxFuture, Step, Work};
use krishiv_platform_store::{CrossOrgTx, StoreError};
use krishiv_platform_tenancy::purge::{Emptied, WorkspaceFolders};
use sqlx::PgConnection;
use tokio::task::{JoinHandle, JoinSet};
use uuid::Uuid;

use crate::managed::StorageRoot;
use crate::pipelines_mount::pipelines_folder;
use crate::system_health::{KeptRoot, StorageFault, check_identity};
use crate::volume_files::storage_cause;

/// How long one object's files are deleted before the purge's step commits and goes on in the next.
const OBJECT_TIME: Duration = Duration::from_mins(1);

/// The names one call of [`FolderBackend::remove_folder`] removes at most.
const NAMES_PER_CALL: u64 = 10_000;

/// The objects one listing of the object store asks for: a page of S3's.
const OBJECTS_PER_PAGE: usize = 1000;

/// The deletes sent to the object store at once.
const DELETES_AT_ONCE: usize = 16;

/// How often the purge's transaction is used while files are deleted: PostgreSQL ends one that is idle for the
/// housekeeping's lease (30 s).
const KEEP_ALIVE: Duration = Duration::from_secs(5);

/// A store that took at least this long to fail is not answering, and gets no other try for [`REST`]: every object
/// in the trash would wait as long.
const SLOW: Duration = Duration::from_secs(5);

/// See [`SLOW`]. Shorter than the purge's period, so every run tries once.
const REST: Duration = Duration::from_mins(5);

/// Hears why an object's files cannot be deleted: a line with its id and no path or key.
pub type PurgeLog = Arc<dyn Fn(&str) + Send + Sync>;

/// A managed storage root that is a folder, as the purge needs it.
#[derive(Clone)]
struct Root {
    url: String,
    backend: FolderBackend,
    kept: KeptRoot,
}

/// A managed storage root in the object store's bucket.
struct BucketRoot {
    url: String,
    /// Ends in `/`, or is empty.
    prefix: String,
}

/// What one try at a folder did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Try {
    removed: u64,
    left: bool,
}

/// Why nothing (more) of an object can be deleted now.
enum Cause {
    /// Its row names no folder this purge may delete.
    Location(&'static str),
    /// The store failed.
    Store(String),
}

/// The trash's folder purge over the install's stores, `B` being its object store. See the module's documentation.
pub struct FolderPurges<B> {
    root: Option<Root>,
    bucket_root: Option<BucketRoot>,
    /// The install has a storage root, which may be one this purge cannot use.
    has_root: bool,
    bucket: Option<Arc<B>>,
    log: PurgeLog,
    /// The cause last logged for each object, or workspace, that is held.
    told: Mutex<HashMap<Uuid, String>>,
    /// Until when a store that did not answer is left alone.
    rest: Mutex<Option<Instant>>,
    object_time: Duration,
}

impl<B> fmt::Debug for FolderPurges<B> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FolderPurges")
            .field("root", &self.root.is_some())
            .field("bucket_root", &self.bucket_root.is_some())
            .field("bucket", &self.bucket.is_some())
            .finish_non_exhaustive()
    }
}

impl<B: StorageBackend + 'static> FolderPurges<B> {
    /// The purge over the storage root (a folder with what identified it at start) and the object store, as far as the
    /// install has them. A folder without its identity is not used.
    #[must_use]
    pub fn new(
        root: Option<(&StorageRoot, Option<KeptRoot>)>,
        bucket: Option<Arc<B>>,
        log: PurgeLog,
    ) -> Self {
        Self {
            has_root: root.is_some(),
            bucket_root: root.as_ref().and_then(|(root, _)| {
                Some(BucketRoot {
                    url: root.url().to_owned(),
                    prefix: root.bucket_prefix()?.to_owned(),
                })
            }),
            root: root.and_then(|(root, kept)| {
                Some(Root {
                    url: root.url().to_owned(),
                    backend: FolderBackend::new(root.folder()?),
                    kept: kept?,
                })
            }),
            bucket,
            log,
            told: Mutex::default(),
            rest: Mutex::default(),
            object_time: OBJECT_TIME,
        }
    }

    /// With at most `time` for one object's files per step.
    #[must_use]
    pub fn with_object_time(mut self, time: Duration) -> Self {
        self.object_time = time;
        self
    }

    async fn remove(&self, folder: &Folder) -> Result<Try, Cause> {
        let until = Instant::now() + self.object_time;
        let mut done = Try::default();
        if let (Folder::Volume(folder) | Folder::BucketTable(folder), Some(bucket)) =
            (folder, &self.bucket)
        {
            done = empty_bucket(bucket, folder, until).await?;
        }
        match (&self.root, folder) {
            (Some(root), Folder::Table(folder) | Folder::Volume(folder)) if !done.left => {
                let under = empty_folder(root, folder, until).await?;
                Ok(Try {
                    removed: done.removed + under.removed,
                    left: under.left,
                })
            }
            _ => Ok(done),
        }
    }

    /// The folder of object `id`, `None` when it has no files of Krishiv's.
    async fn folder_of(
        &self,
        conn: &mut PgConnection,
        org: Uuid,
        workspace: Uuid,
        id: Uuid,
    ) -> Result<Result<Option<Folder>, Cause>, StoreError> {
        let table: Option<(bool, String)> =
            sqlx::query_as("SELECT managed, location FROM tables WHERE object_id = $1")
                .bind(id)
                .fetch_optional(&mut *conn)
                .await?;
        if let Some((managed, location)) = table {
            if !managed {
                return Ok(Ok(None));
            }
            let folder = match (&self.root, &self.bucket_root, &self.bucket) {
                (Some(root), _, _) => location
                    .strip_prefix(&root.url)
                    .and_then(|path| own_folder("", path, org, workspace, 't', id))
                    .map(Folder::Table),
                (None, Some(root), Some(_)) => location
                    .strip_prefix(&root.url)
                    .and_then(|path| own_folder(&root.prefix, path, org, workspace, 't', id))
                    .map(Folder::BucketTable),
                _ => {
                    return Ok(Err(Cause::Location(
                        "this install has no managed storage root",
                    )));
                }
            };
            return Ok(folder.map(Some).ok_or(Cause::Location(
                "its location is not its own folder below the managed storage root",
            )));
        }
        let volume: Option<(String, String)> =
            sqlx::query_as("SELECT kind, location FROM volumes WHERE object_id = $1")
                .bind(id)
                .fetch_optional(&mut *conn)
                .await?;
        Ok(match volume {
            None => Err(Cause::Location(
                "nothing here deletes the files of its kind",
            )),
            Some((kind, _)) if kind != "managed" => Ok(None),
            Some(_) if self.root.is_none() && self.bucket.is_none() => {
                Err(Cause::Location("this install has no store for volumes"))
            }
            Some((_, location)) => own_folder("", &location, org, workspace, 'v', id)
                .map(|folder| Some(Folder::Volume(folder)))
                .ok_or(Cause::Location(
                    "its location is not its own folder in the volumes' store",
                )),
        })
    }

    /// Logs why `what`, the files of `id`, stay, unless that is what was logged last.
    fn hold(&self, id: Uuid, what: &str, cause: &Cause) -> Purged {
        let cause = match cause {
            Cause::Location(why) => (*why).to_owned(),
            Cause::Store(why) => why.clone(),
        };
        let mut told = self.told.lock().unwrap_or_else(PoisonError::into_inner);
        if told.get(&id) != Some(&cause) {
            (self.log)(&format!(
                "the files of {what} {id} cannot be deleted: {cause}"
            ));
            told.insert(id, cause);
        }
        Purged::Held
    }

    fn resting(&self) -> bool {
        self.rest
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .is_some_and(|until| Instant::now() < until)
    }

    /// Deletes `folder`, the files of `id` (a `what`), for as long as one step has.
    async fn empty_one(
        &self,
        conn: &mut PgConnection,
        id: Uuid,
        what: &str,
        folder: &Folder,
    ) -> Result<Purged, StoreError> {
        if self.resting() {
            return Ok(Purged::Held);
        }
        let started = Instant::now();
        match keep_alive(conn, self.remove(folder)).await? {
            Ok(Try { left: false, .. }) => {
                self.told
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .remove(&id);
                Ok(Purged::Done)
            }
            Ok(Try { removed: 0, .. }) => Ok(self.hold(
                id,
                what,
                &Cause::Store("the store still lists files after their deletion".to_owned()),
            )),
            Ok(_) => Ok(Purged::More),
            Err(cause) => {
                if started.elapsed() >= SLOW {
                    *self.rest.lock().unwrap_or_else(PoisonError::into_inner) =
                        Some(Instant::now() + REST);
                }
                Ok(self.hold(id, what, &cause))
            }
        }
    }

    /// The folder of a workspace's pipelines, `None` in an install without a storage root, whose pipelines have none.
    fn pipelines_of(&self, org: Uuid, workspace: Uuid) -> Result<Option<Folder>, Cause> {
        let below = |prefix: &str| {
            Prefix::folder(&format!("{}/", pipelines_folder(prefix, org, workspace)))
                .map_err(|e| Cause::Store(storage_cause(&e)))
        };
        match (&self.root, &self.bucket_root, &self.bucket) {
            (Some(_), _, _) => below("").map(|folder| Some(Folder::Table(folder))),
            (None, Some(root), Some(_)) => {
                below(&root.prefix).map(|folder| Some(Folder::BucketTable(folder)))
            }
            _ if self.has_root => Err(Cause::Location("the managed storage root cannot be used")),
            _ => Ok(None),
        }
    }
}

impl<B: StorageBackend + 'static> WorkspaceFolders for FolderPurges<B> {
    fn empty<'a>(
        &'a self,
        conn: &'a mut PgConnection,
        org_id: Uuid,
        workspace_id: Uuid,
    ) -> BoxFuture<'a, Result<Emptied, StoreError>> {
        const WHAT: &str = "the pipelines of deleted workspace";
        Box::pin(async move {
            let purged = match self.pipelines_of(org_id, workspace_id) {
                Ok(None) => Purged::Done,
                Ok(Some(folder)) => self.empty_one(conn, workspace_id, WHAT, &folder).await?,
                Err(cause) => self.hold(workspace_id, WHAT, &cause),
            };
            Ok(match purged {
                Purged::Done => Emptied::Done,
                Purged::More => Emptied::More,
                Purged::Held => Emptied::Held,
            })
        })
    }
}

impl<B: StorageBackend + 'static> FolderPurge for FolderPurges<B> {
    fn purge<'a>(
        &'a self,
        conn: &'a mut PgConnection,
        org_id: Uuid,
        workspace_id: Uuid,
        object_id: Uuid,
    ) -> BoxFuture<'a, Result<Purged, StoreError>> {
        const WHAT: &str = "dropped object";
        Box::pin(async move {
            match self
                .folder_of(conn, org_id, workspace_id, object_id)
                .await?
            {
                Ok(Some(folder)) => self.empty_one(conn, object_id, WHAT, &folder).await,
                Ok(None) => Ok(Purged::Done),
                Err(cause) => Ok(self.hold(object_id, WHAT, &cause)),
            }
        })
    }
}

/// An object's own folder, or the folder of a workspace's pipelines, which lies where tables do.
enum Folder {
    /// Below the storage root's folder.
    Table(Prefix),
    /// In the bucket, the storage root's prefix included.
    BucketTable(Prefix),
    /// Below the top of either store.
    Volume(Prefix),
}

/// `path` as the folder of object `id`: `o/<org>/w/<workspace>/…/<kind>/<id>`, with or without the last `/`,
/// put below `root` (a prefix ending in `/`, or empty). `None` for anything else, so a wrong row never makes the purge
/// delete another object's files.
fn own_folder(
    root: &str,
    path: &str,
    org: Uuid,
    workspace: Uuid,
    kind: char,
    id: Uuid,
) -> Option<Prefix> {
    let path = path.strip_suffix('/').unwrap_or(path);
    if !path.starts_with(&format!("o/{org}/w/{workspace}/"))
        || !path.ends_with(&format!("/{kind}/{id}"))
    {
        return None;
    }
    Prefix::folder(&format!("{root}{path}/")).ok()
}

/// Runs `work` while `conn`'s transaction is used often enough that PostgreSQL does not end it as idle.
async fn keep_alive<T>(
    conn: &mut PgConnection,
    work: impl Future<Output = T>,
) -> Result<T, StoreError> {
    let mut work = pin!(work);
    loop {
        tokio::select! {
            biased;
            done = &mut work => return Ok(done),
            () = tokio::time::sleep(KEEP_ALIVE) => {
                sqlx::query("SELECT 1").execute(&mut *conn).await?;
            }
        }
    }
}

/// Removes `folder` below the storage root until it is gone or `until` has passed (one call at least).
async fn empty_folder(root: &Root, folder: &Prefix, until: Instant) -> Result<Try, Cause> {
    let kept = root.kept.clone();
    let fault = tokio::task::spawn_blocking(move || check_identity(&kept))
        .await
        .map_err(|_| Cause::Store("the check of the storage root did not finish".to_owned()))?;
    if let Some(fault) = fault {
        return Err(Cause::Store(
            match fault {
                StorageFault::Replaced => {
                    "the managed storage root is not the folder this process started with"
                }
                _ => "the managed storage root cannot be used",
            }
            .to_owned(),
        ));
    }
    let mut done = Try::default();
    loop {
        let step = root
            .backend
            .remove_folder(folder, NAMES_PER_CALL)
            .await
            .map_err(|e| Cause::Store(storage_cause(&e)))?;
        done.removed += step.removed;
        done.left = step.left;
        if !step.left || Instant::now() >= until {
            return Ok(done);
        }
    }
}

/// Deletes the objects under `folder` a page at a time, until a listing finds none or `until` has passed (some deletes
/// at least). In a bucket with versions the store keeps the old ones for as long as the bucket's rules say.
///
/// A page that starts with an object the page before it deleted ends the try with nothing removed: the store
/// acknowledges deletes and does not do them. Objects whose key is no [`Prefix`] are left; a page of nothing else
/// fails the try.
async fn empty_bucket<B: StorageBackend + 'static>(
    bucket: &Arc<B>,
    folder: &Prefix,
    until: Instant,
) -> Result<Try, Cause> {
    let store = |e: StorageError| Cause::Store(storage_cause(&e));
    let mut removed = 0;
    let mut deleted_first: Option<Prefix> = None;
    loop {
        let page = bucket
            .list_some(folder, OBJECTS_PER_PAGE)
            .await
            .map_err(store)?;
        if page.is_empty() {
            return Ok(Try {
                removed,
                left: false,
            });
        }
        let keys: Vec<Prefix> = page
            .iter()
            .filter_map(|entry| Prefix::key(&entry.key).ok())
            .collect();
        let first = keys.first().cloned();
        if first.is_none() {
            return Err(Cause::Store(
                "the store has files under names that cannot be deleted from here".to_owned(),
            ));
        }
        if first == deleted_first {
            return Ok(Try {
                removed: 0,
                left: true,
            });
        }
        deleted_first = first;
        let mut keys = keys.into_iter();
        let mut running = JoinSet::new();
        loop {
            while running.len() < DELETES_AT_ONCE
                && (removed == 0 || Instant::now() < until)
                && let Some(key) = keys.next()
            {
                let bucket = Arc::clone(bucket);
                running.spawn(async move { bucket.delete(&key).await });
            }
            match running.join_next().await {
                None => break,
                Some(Ok(deleted)) => {
                    deleted.map_err(store)?;
                    removed += 1;
                }
                Some(Err(_)) => {
                    return Err(Cause::Store("a delete did not finish".to_owned()));
                }
            }
        }
        if keys.len() > 0 {
            return Ok(Try {
                removed,
                left: true,
            });
        }
    }
}

/// The housekeeping work `storage.temporary_files`: removes the temporary files that copies which stopped half-way
/// left in the managed storage root ([`FolderBackend::sweep_temp`]).
///
/// The root is read whole, which takes long on a large one, so the sweep runs beside the housekeeping's step and
/// holds no transaction. One still running when the next is due goes on alone.
pub struct TemporaryFiles {
    root: FolderBackend,
    log: PurgeLog,
    running: Mutex<Option<JoinHandle<()>>>,
}

impl fmt::Debug for TemporaryFiles {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TemporaryFiles").finish_non_exhaustive()
    }
}

impl TemporaryFiles {
    /// The sweep of the storage root's folder `root`.
    #[must_use]
    pub fn new(root: &Path, log: PurgeLog) -> Self {
        Self {
            root: FolderBackend::new(root),
            log,
            running: Mutex::default(),
        }
    }
}

impl Work for TemporaryFiles {
    fn name(&self) -> &'static str {
        "storage.temporary_files"
    }

    fn period(&self) -> SignedDuration {
        SignedDuration::from_hours(6)
    }

    fn run<'a>(
        &'a self,
        _tx: &'a mut CrossOrgTx,
        now: Timestamp,
    ) -> BoxFuture<'a, Result<Step, StoreError>> {
        Box::pin(async move {
            let mut running = self.running.lock().unwrap_or_else(PoisonError::into_inner);
            if running.as_ref().is_none_or(JoinHandle::is_finished) {
                let (root, log) = (self.root.clone(), Arc::clone(&self.log));
                *running = Some(tokio::spawn(async move {
                    match root.sweep_temp(None, now).await {
                        Ok(swept) if swept.removed + swept.skipped > 0 => log(&format!(
                            "{} temporary files older than a day removed from the managed storage root, {} names \
                             skipped",
                            swept.removed, swept.skipped
                        )),
                        Ok(_) => {}
                        Err(e) => log(&format!(
                            "the temporary files of the managed storage root were not swept: {}",
                            storage_cause(&e)
                        )),
                    }
                }));
            }
            Ok(Step::Done)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_objects_own_folder_is_deleted() {
        let (org, ws, id) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let other = Uuid::new_v4();
        let good = [
            format!("o/{org}/w/{ws}/c/{other}/v/{id}/"),
            format!("o/{org}/w/{ws}/c/{other}/v/{id}"),
            format!("o/{org}/w/{ws}/c/{other}/users/{other}/v/{id}/"),
            format!("o/{org}/w/{ws}/v/{id}/"),
        ];
        for path in &good {
            for root in ["", "lake/"] {
                let folder = own_folder(root, path, org, ws, 'v', id);
                assert_eq!(
                    folder.as_ref().map(Prefix::as_str),
                    Some(format!("{root}{}/", path.trim_end_matches('/')).as_str())
                );
            }
        }
        let bad = [
            String::new(),
            "/".to_owned(),
            format!("o/{org}/w/{ws}/"),
            format!("o/{org}/w/{ws}/c/{other}/v/{other}/"),
            format!("o/{org}/w/{ws}/c/{other}/t/{id}/"),
            format!("o/{org}/w/{other}/c/{other}/v/{id}/"),
            format!("o/{other}/w/{ws}/c/{other}/v/{id}/"),
            format!("o/{org}/w/{ws}/../{other}/v/{id}/"),
            format!("o/{org}/w/{ws}/c//v/{id}/"),
            format!("/o/{org}/w/{ws}/v/{id}/"),
            format!("o/{org}/w/{ws}/v/{id}//"),
        ];
        for path in &bad {
            for root in ["", "lake/"] {
                assert_eq!(
                    own_folder(root, path, org, ws, 'v', id),
                    None,
                    "{root} {path}"
                );
            }
        }
    }
}
