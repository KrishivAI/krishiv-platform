// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Step 5 of the commit path (T2, S1) over a whole commit: every path in the new metadata lies under the table's
//! location, and so does every path in the manifests the commit brings. A manifest is read unless the manifest list
//! of a **stored** parent snapshot holds it, whatever snapshot id it claims; a parent the same commit brings
//! vouches for nothing by itself (two new snapshots naming each other as parent would leave both unread). The
//! manifests read give the commit's byte change.
//!
//! Every path is checked before it is read, and the reads run under a `read` key cut for the table, not with an
//! identity of `platformd`'s own. Decoding a manifest list or a manifest runs on the blocking pool: one file may
//! take long, and an async worker must not wait for it.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, LazyLock, Mutex, PoisonError, Weak};

use serde_json::{Map, Value};
use tokio::sync::{AcquireError, OwnedSemaphorePermit, Semaphore};
use uuid::Uuid;

use crate::iceberg::commit::hooks::CommitBytes;
use crate::iceberg::commit::location::{PathOutsideTable, TableLocation, file_url};
use crate::iceberg::commit::manifest::{self, FileEntry, ManifestError, Status};
use crate::iceberg::commit::metadata::TableMetadata;

/// A manifest list or manifest above this size is refused unread.
pub const MAX_FILE: u64 = 256 << 20;
/// The bytes of all manifest lists and manifests one commit may make this check read, the parents' lists included.
/// [`MAX_FILE`] bounds one file, and a commit names any number of them.
pub const MAX_COMMIT_READ: u64 = 1 << 30;

/// Why a file was not read.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ReadError {
    /// No file has the path.
    #[error("it does not exist")]
    Missing,
    /// The file is larger than the bound it was read with.
    #[error("it is too large")]
    TooLarge,
    /// The store could not answer.
    #[error("the object store failed: {0}")]
    Store(String),
}

/// A read of one whole file.
pub type ReadFuture<'a> = Pin<Box<dyn Future<Output = Result<Vec<u8>, ReadError>> + Send + 'a>>;

/// The table's files, as step 5 reads them.
pub trait Files: Send + Sync {
    /// The file at `path` (an address [`TableLocation::check`] passed, a local one as `file:///x`), at most `max`
    /// bytes of it.
    fn read<'a>(&'a self, path: &'a str, max: u64) -> ReadFuture<'a>;
}

/// Why step 5 refused a commit.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CheckError {
    /// A path lies outside the table's location.
    #[error(transparent)]
    Outside(#[from] PathOutsideTable),
    /// The new metadata lacks a path this check needs, or holds one it cannot follow.
    #[error("{0}")]
    Malformed(String),
    /// A manifest list or manifest is not readable whole.
    #[error("the file `{path}` is refused: {source}")]
    Manifest {
        /// The file.
        path: String,
        /// What is wrong with it.
        source: ManifestError,
    },
    /// The commit's manifest lists and manifests are past the bound of one commit ([`MAX_COMMIT_READ`]).
    #[error(
        "the manifest lists and manifests this commit brings are over {limit} bytes in total; commit fewer snapshots \
         or files at a time"
    )]
    TooMuch {
        /// The bound.
        limit: u64,
    },
    /// The decoding of a file stopped before it answered (a defect: the decoder panicked).
    #[error("the decoding of `{0}` stopped")]
    Stopped(String),
    /// A manifest list or manifest could not be read.
    #[error("the file `{path}` cannot be read: {source}")]
    Read {
        /// The file.
        path: String,
        /// Why.
        source: ReadError,
    },
}

/// The refusal inside one manifest, before its path is put to it.
enum Entry {
    Outside(PathOutsideTable),
    Manifest(ManifestError),
}

impl From<ManifestError> for Entry {
    fn from(e: ManifestError) -> Self {
        Self::Manifest(e)
    }
}

/// Checks every path `new` brings against `location` and returns the bytes the commit changes, the new metadata file
/// itself left out (the caller writes it and knows its size). `old` is the stored metadata, `None` for a create or a
/// register: then every snapshot is new. `head` is the stored snapshot the commit writes on, `main`'s or the branch's: only
/// what it removes from there counts as removed. `limit` bounds the bytes of all lists and manifests it reads
/// ([`MAX_COMMIT_READ`] by default). A request has one bound for all its tables: `left` is what the tables before this
/// one left of `limit`, and holds what this one leaves when it passes.
///
/// # Errors
/// [`CheckError`], the first one met.
pub(crate) async fn check_with(
    files: &dyn Files,
    location: &TableLocation,
    (old, new): (Option<&TableMetadata>, &TableMetadata),
    head: Option<i64>,
    (limit, left): (u64, &mut u64),
) -> Result<CommitBytes, CheckError> {
    let mut reads = Reads {
        files,
        location,
        limit,
        left: *left,
    };
    location.check_location(
        new.location()
            .ok_or_else(|| malformed("the table metadata has no `location`"))?,
    )?;
    path_properties(location, new)?;
    let mut sizes = Sizes::default();
    for list in ["statistics", "partition-statistics"] {
        statistics(location, old, new, list, &mut sizes)?;
    }

    let stored = old.map(snapshots).transpose()?.unwrap_or_default();
    // The manifests a stored snapshot's list holds, or this commit's check has read, each as [`file_url`] spells it.
    let mut known = BTreeSet::new();
    let mut parents_read = BTreeSet::new();
    for snapshot in snapshots(new)? {
        // Compared whole: a snapshot removed and added again under its id is new.
        if stored.contains(&snapshot) {
            continue;
        }
        let parent = snapshot.get("parent-snapshot-id").and_then(Value::as_i64);
        if let Some(id) = parent
            && parents_read.insert(id)
            && let Some(parent) = stored.iter().find(|s| snapshot_id(s) == Some(id))
            && parent.contains_key("manifest-list")
        {
            let path = list_path(parent)?;
            let (_, rows) = read_list(&mut reads, path).await?;
            known.extend(rows.iter().map(|row| file_url(row).into_owned()));
        }
        let path = list_path(snapshot)?;
        let (size, rows) = read_list(&mut reads, path).await?;
        sizes.add(path, size);
        for row in rows {
            if known.contains(file_url(&row).as_ref()) {
                continue;
            }
            let file = reads.read(&row).await?;
            sizes.add(&row, file.len() as u64);
            let counts_removed = parent.is_some() && parent == head;
            sizes = read_manifest(location, &row, file, counts_removed, sizes).await?;
            known.insert(file_url(&row).into_owned());
        }
    }
    *left = reads.left;
    Ok(sizes.total())
}

fn malformed(message: impl Into<String>) -> CheckError {
    CheckError::Malformed(message.into())
}

/// The sizes a commit adds and removes, once per path: deletion vectors share a Puffin file.
#[derive(Default)]
struct Sizes {
    added: BTreeMap<String, u64>,
    removed: BTreeMap<String, u64>,
}

impl Sizes {
    fn add(&mut self, path: &str, size: u64) {
        grow(&mut self.added, path, size);
    }

    fn total(&self) -> CommitBytes {
        let sum = |sizes: &mut dyn Iterator<Item = u64>| sizes.fold(0, u64::saturating_add);
        CommitBytes {
            added: sum(&mut self.added.values().copied()),
            // A file the same commit adds and removes was never in the stored snapshot.
            removed: sum(&mut self
                .removed
                .iter()
                .filter(|(path, _)| !self.added.contains_key(*path))
                .map(|(_, size)| *size)),
        }
    }
}

/// Two entries that state one path's size differently count as the larger.
fn grow(sizes: &mut BTreeMap<String, u64>, path: &str, size: u64) {
    let held = sizes.entry(file_url(path).into_owned()).or_default();
    *held = size.max(*held);
}

/// `write.data.path`, `write.metadata.path`, `write.object-storage.path` and every other `write.*.path`: the
/// location itself or a folder under it.
fn path_properties(location: &TableLocation, new: &TableMetadata) -> Result<(), CheckError> {
    let properties = new.as_map().get("properties").and_then(Value::as_object);
    for (key, value) in properties.into_iter().flatten() {
        if !(key.starts_with("write.") && key.ends_with(".path")) {
            continue;
        }
        let path = value
            .as_str()
            .ok_or_else(|| malformed(format!("the property `{key}` is not a string")))?;
        if location.check_location(path).is_err() {
            location
                .check(path.strip_suffix('/').unwrap_or(path))
                .map_err(|_| PathOutsideTable {
                    path: path.to_owned(),
                })?;
        }
    }
    Ok(())
}

/// The files of `list` (`statistics` or `partition-statistics`); the ones the stored metadata does not hold add
/// their stated size. A local path is compared as [`file_url`] spells it.
fn statistics(
    location: &TableLocation,
    old: Option<&TableMetadata>,
    new: &TableMetadata,
    list: &str,
    sizes: &mut Sizes,
) -> Result<(), CheckError> {
    let spelled = |file: &Map<String, Value>| {
        let mut file = file.clone();
        if let Some(Value::String(path)) = file.get_mut("statistics-path") {
            *path = file_url(path).into_owned();
        }
        file
    };
    let stored = old.map(|m| items(m, list)).transpose()?.unwrap_or_default();
    let stored: Vec<_> = stored.into_iter().map(spelled).collect();
    for file in items(new, list)? {
        let path = file
            .get("statistics-path")
            .and_then(Value::as_str)
            .ok_or_else(|| malformed(format!("a file of `{list}` has no `statistics-path`")))?;
        location.check(path)?;
        if !stored.contains(&spelled(file)) {
            let size = file.get("file-size-in-bytes").and_then(Value::as_u64);
            sizes.add(path, size.unwrap_or(0));
        }
    }
    Ok(())
}

fn items<'a>(
    meta: &'a TableMetadata,
    key: &str,
) -> Result<Vec<&'a Map<String, Value>>, CheckError> {
    let of = || malformed(format!("`{key}` is not a list of objects"));
    match meta.as_map().get(key) {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Array(all)) => all.iter().map(|v| v.as_object().ok_or_else(of)).collect(),
        Some(_) => Err(of()),
    }
}

fn snapshots(meta: &TableMetadata) -> Result<Vec<&Map<String, Value>>, CheckError> {
    items(meta, "snapshots")
}

fn snapshot_id(snapshot: &Map<String, Value>) -> Option<i64> {
    snapshot.get("snapshot-id").and_then(Value::as_i64)
}

/// A snapshot's manifest list. Format version 1 may write the manifests inline (`manifests`) instead; a reader that
/// takes them would see files this check did not, so a snapshot with them is refused.
fn list_path(snapshot: &Map<String, Value>) -> Result<&str, CheckError> {
    let id = snapshot_id(snapshot).unwrap_or(-1);
    if snapshot.get("manifests").is_some_and(|m| !m.is_null()) {
        return Err(malformed(format!(
            "the snapshot {id} lists its manifests inline; write a manifest list"
        )));
    }
    snapshot
        .get("manifest-list")
        .and_then(Value::as_str)
        .ok_or_else(|| malformed(format!("the snapshot {id} has no `manifest-list`")))
}

/// A manifest list above this size is not counted ([`manifest_count`]).
const MAX_COUNTED: u64 = 32 << 20;
/// The manifest lists read and counted at once: each may take [`MAX_COUNTED`], and more once decoded.
const COUNTED: usize = 8;
/// Those of one organisation, so its slow store alone does not hold up the others. The slow stores of four can: a
/// turn is held during the read too, since the read's memory is what it bounds. The caller's time limit ends such a
/// read, and who gets no turn within its own answers that the number is not known.
const COUNTED_OF_ORG: usize = 2;
static COUNTING: LazyLock<Turns> = LazyLock::new(Turns::new);

/// Who may count now.
struct Turns {
    all: Arc<Semaphore>,
    /// The organisations with a count that runs or waits. A semaphore lives as long as such a count does.
    orgs: Mutex<HashMap<Uuid, Weak<Semaphore>>>,
}

impl Turns {
    fn new() -> Self {
        Self {
            all: Arc::new(Semaphore::new(COUNTED)),
            orgs: Mutex::default(),
        }
    }

    /// Waits for a turn. The organisation's own part first: who waits for it takes nothing of the rest.
    async fn take(&self, org: Uuid) -> Result<[OwnedSemaphorePermit; 2], AcquireError> {
        let own = self.of(org).acquire_owned().await?;
        let all = Arc::clone(&self.all).acquire_owned().await?;
        Ok([all, own])
    }

    fn of(&self, org: Uuid) -> Arc<Semaphore> {
        let mut orgs = self.orgs.lock().unwrap_or_else(PoisonError::into_inner);
        orgs.retain(|_, part| part.strong_count() > 0);
        if let Some(part) = orgs.get(&org).and_then(Weak::upgrade) {
            return part;
        }
        let part = Arc::new(Semaphore::new(COUNTED_OF_ORG));
        orgs.insert(org, Arc::downgrade(&part));
        part
    }
}

/// The manifests of the stored snapshot `id`: those its manifest list names, or its inline ones (format version 1).
/// A turn of the organisation `org` is held until the decoding ends, also when the caller stops waiting for it.
///
/// # Errors
/// [`CheckError`] when the metadata has no such snapshot, or its list lies outside the table or cannot be read.
pub async fn manifest_count(
    org: Uuid,
    files: &dyn Files,
    location: &TableLocation,
    meta: &TableMetadata,
    id: i64,
) -> Result<usize, CheckError> {
    let snapshot = snapshots(meta)?
        .into_iter()
        .find(|s| snapshot_id(s) == Some(id))
        .ok_or_else(|| malformed(format!("the snapshot {id} is not in the metadata")))?;
    if let Some(inline) = snapshot.get("manifests").and_then(Value::as_array) {
        return Ok(inline.len());
    }
    let path = list_path(snapshot)?;
    location.check(path)?;
    let turn = COUNTING
        .take(org)
        .await
        .map_err(|_| CheckError::Stopped(path.to_owned()))?;
    let file = files
        .read(&file_url(path), MAX_COUNTED)
        .await
        .map_err(|source| CheckError::Read {
            path: path.to_owned(),
            source,
        })?;
    tokio::task::spawn_blocking(move || {
        let _turn = turn;
        manifest::manifest_list(&file).map(|rows| rows.len())
    })
    .await
    .map_err(|_| CheckError::Stopped(path.to_owned()))?
    .map_err(|source| CheckError::Manifest {
        path: path.to_owned(),
        source,
    })
}

/// The reads of one commit's check, and the bytes it may still read.
struct Reads<'a> {
    files: &'a dyn Files,
    location: &'a TableLocation,
    limit: u64,
    left: u64,
}

impl Reads<'_> {
    /// The file at `path`, once the path is checked. A file past what is left is refused by the store's own bound,
    /// so it is never held in memory.
    async fn read(&mut self, path: &str) -> Result<Vec<u8>, CheckError> {
        self.location.check(path)?;
        let max = MAX_FILE.min(self.left);
        let file = self
            .files
            .read(&file_url(path), max)
            .await
            .map_err(|source| match source {
                ReadError::TooLarge if max < MAX_FILE => CheckError::TooMuch { limit: self.limit },
                source => CheckError::Read {
                    path: path.to_owned(),
                    source,
                },
            })?;
        self.left = self.left.saturating_sub(file.len() as u64);
        Ok(file)
    }
}

/// A manifest list's size and the paths it holds.
async fn read_list(reads: &mut Reads<'_>, path: &str) -> Result<(u64, Vec<String>), CheckError> {
    let file = reads.read(path).await?;
    let size = file.len() as u64;
    let rows = tokio::task::spawn_blocking(move || manifest::manifest_list(&file))
        .await
        .map_err(|_| CheckError::Stopped(path.to_owned()))?
        .map_err(|source| CheckError::Manifest {
            path: path.to_owned(),
            source,
        })?;
    Ok((size, rows.into_iter().map(|row| row.path).collect()))
}

/// Checks every path of the manifest, the deleted entries' too, and adds up its sizes. `counts_removed`: the
/// manifest is of a snapshot on top of the current one, so its deleted entries leave the current snapshot. Runs on
/// the blocking pool and gives `sizes` back with the manifest's added.
async fn read_manifest(
    location: &TableLocation,
    path: &str,
    file: Vec<u8>,
    counts_removed: bool,
    sizes: Sizes,
) -> Result<Sizes, CheckError> {
    let (location, owned) = (location.clone(), path.to_owned());
    tokio::task::spawn_blocking(move || {
        let mut sizes = sizes;
        decode_manifest(&location, &owned, &file, counts_removed, &mut sizes).map(|()| sizes)
    })
    .await
    .map_err(|_| CheckError::Stopped(path.to_owned()))?
}

fn decode_manifest(
    location: &TableLocation,
    path: &str,
    file: &[u8],
    counts_removed: bool,
    sizes: &mut Sizes,
) -> Result<(), CheckError> {
    manifest::manifest(file, |entry: FileEntry| {
        location.check(&entry.path).map_err(Entry::Outside)?;
        if let Some(referenced) = &entry.referenced {
            location.check(referenced).map_err(Entry::Outside)?;
        }
        match entry.status {
            Status::Added => sizes.add(&entry.path, entry.size),
            // A deletion vector's size is its whole Puffin file's, which other vectors may still use: not counted.
            Status::Deleted if counts_removed && entry.referenced.is_none() => {
                grow(&mut sizes.removed, &entry.path, entry.size);
            }
            Status::Deleted | Status::Existing => {}
        }
        Ok(())
    })
    .map_err(|e| match e {
        Entry::Outside(e) => CheckError::Outside(e),
        Entry::Manifest(source) => CheckError::Manifest {
            path: path.to_owned(),
            source,
        },
    })
}

#[cfg(test)]
mod tests {
    #![expect(
        clippy::expect_used,
        reason = "tests: a failed expect is the test failing"
    )]

    use std::sync::Mutex;

    use serde_json::json;

    use super::*;
    use crate::iceberg::commit::tests as avro;

    /// [`check_with`] for a request of one table.
    async fn check(
        files: &dyn Files,
        location: &TableLocation,
        old: Option<&TableMetadata>,
        new: &TableMetadata,
        head: Option<i64>,
        limit: u64,
    ) -> Result<CommitBytes, CheckError> {
        let mut left = limit;
        check_with(files, location, (old, new), head, (limit, &mut left)).await
    }

    const ROOT: &str = "s3://b/t/";

    /// Files in memory, and the order they were read in.
    #[derive(Default)]
    struct Mem {
        files: BTreeMap<String, Vec<u8>>,
        read: Mutex<Vec<String>>,
    }

    impl Files for Mem {
        fn read<'a>(&'a self, path: &'a str, max: u64) -> ReadFuture<'a> {
            Box::pin(async move {
                self.read
                    .lock()
                    .expect("lock")
                    .push(path.strip_prefix(ROOT).unwrap_or(path).to_owned());
                let file = self.files.get(path).ok_or(ReadError::Missing)?;
                if file.len() as u64 > max {
                    return Err(ReadError::TooLarge);
                }
                Ok(file.clone())
            })
        }
    }

    impl Mem {
        /// Writes a manifest of `(status, path, size, referenced)`; returns its size.
        fn manifest(&mut self, name: &str, entries: &[(i64, &str, i64, Option<&str>)]) -> u64 {
            let rows: Vec<_> = entries
                .iter()
                .map(|(status, path, size, dv)| avro::entry(*status, path, *size, *dv))
                .collect();
            self.put(name, avro::file(avro::ENTRY, None, &rows))
        }

        /// Writes a manifest list; returns its size.
        fn list(&mut self, name: &str, manifests: &[&str]) -> u64 {
            let rows: Vec<_> = manifests
                .iter()
                .map(|m| avro::list_row(&under(m), 1))
                .collect();
            self.put(name, avro::file(avro::LIST, None, &rows))
        }

        fn put(&mut self, name: &str, file: Vec<u8>) -> u64 {
            let size = file.len() as u64;
            self.files.insert(under(name), file);
            size
        }

        fn reads(&self) -> Vec<String> {
            std::mem::take(&mut self.read.lock().expect("lock"))
        }
    }

    fn under(name: &str) -> String {
        if name.contains("://") {
            name.to_owned()
        } else {
            format!("{ROOT}{name}")
        }
    }

    fn snapshot(id: i64, parent: Option<i64>, list: &str) -> Value {
        json!({"snapshot-id": id, "parent-snapshot-id": parent, "manifest-list": under(list)})
    }

    fn meta(current: i64, snapshots: &[Value]) -> TableMetadata {
        md(json!({"location": "s3://b/t", "current-snapshot-id": current, "snapshots": snapshots}))
    }

    fn md(value: Value) -> TableMetadata {
        TableMetadata::from_value(value).expect("an object")
    }

    async fn run(
        files: &Mem,
        old: Option<&TableMetadata>,
        new: &TableMetadata,
    ) -> Result<CommitBytes, CheckError> {
        let location = TableLocation::parse("s3://b/t").expect("location");
        let head = old.and_then(TableMetadata::current_snapshot_id);
        check(files, &location, old, new, head, MAX_COMMIT_READ).await
    }

    fn outside(path: &str) -> CheckError {
        CheckError::Outside(PathOutsideTable {
            path: path.to_owned(),
        })
    }

    /// A table whose snapshot 1 holds manifest `m1`.
    fn table() -> (Mem, TableMetadata) {
        let mut files = Mem::default();
        files.manifest("m1", &[(1, "s3://b/t/d1", 10, None)]);
        files.list("l1", &["m1"]);
        (files, meta(1, &[snapshot(1, None, "l1")]))
    }

    #[tokio::test]
    async fn only_the_manifests_the_parents_list_lacks_are_read() {
        let (mut files, old) = table();
        let m2 = files.manifest(
            "m2",
            &[
                (1, "s3://b/t/d2", 100, None),
                (2, "s3://b/t/d1", 10, None),
                (0, "s3://b/t/d0", 7, None),
            ],
        );
        let l2 = files.list("l2", &["m1", "m2"]);
        let new = meta(2, &[snapshot(1, None, "l1"), snapshot(2, Some(1), "l2")]);
        assert_eq!(
            run(&files, Some(&old), &new).await,
            Ok(CommitBytes {
                added: 100 + m2 + l2,
                removed: 10
            })
        );
        assert_eq!(files.reads(), ["l1", "l2", "m2"]);
        // Written on another head than snapshot 1, a branch's: what it deletes of snapshot 1 is not that head's.
        let location = TableLocation::parse("s3://b/t").expect("location");
        let elsewhere = check(
            &files,
            &location,
            Some(&old),
            &new,
            Some(9),
            MAX_COMMIT_READ,
        )
        .await;
        assert_eq!(elsewhere.map(|bytes| bytes.removed), Ok(0));
        files.reads();
        // Nothing new: nothing is read.
        assert_eq!(
            run(&files, Some(&new), &new).await,
            Ok(CommitBytes::default())
        );
        assert_eq!(files.reads(), Vec::<String>::new());
    }

    #[tokio::test]
    async fn a_stored_statistics_file_in_hadoops_spelling_is_not_added_again() {
        let files = Mem::default();
        let location = TableLocation::parse("file:///t").expect("location");
        for list in ["statistics", "partition-statistics"] {
            let with = |path: &str| {
                md(json!({"location": "file:///t", "snapshots": [],
                    list: [{"snapshot-id": 1, "statistics-path": path, "file-size-in-bytes": 5}]}))
            };
            for (stored, sent, added) in [
                ("file:///t/s", "file:/t/s", 0),
                ("file:/t/s", "file:///t/s", 0),
                ("file:///t/s", "file:/t/new", 5),
            ] {
                let (old, new) = (with(stored), with(sent));
                let got = check(&files, &location, Some(&old), &new, None, MAX_COMMIT_READ).await;
                assert_eq!(got.map(|b| b.added), Ok(added), "{list}: {stored}, {sent}");
            }
        }
    }

    /// Spark's Hadoop paths have one slash after `file:`, the table's own files three: one file either way, read and
    /// counted once.
    #[tokio::test]
    async fn hadoops_file_paths_are_read_and_counted_as_the_urls_they_name() {
        let mut files = Mem::default();
        files.put(
            "file:///t/m1",
            avro::file(
                avro::ENTRY,
                None,
                &[avro::entry(1, "file:///t/d1", 10, None)],
            ),
        );
        let m2 = files.put(
            "file:///t/m2",
            avro::file(
                avro::ENTRY,
                None,
                &[
                    avro::entry(1, "file:/t/d2", 100, None),
                    avro::entry(2, "file:/t/d1", 10, None),
                    avro::entry(2, "file:///t/d1", 10, None),
                ],
            ),
        );
        files.put(
            "file:///t/l1",
            avro::file(avro::LIST, None, &[avro::list_row("file:///t/m1", 1)]),
        );
        let l2 = files.put(
            "file:///t/l2",
            avro::file(
                avro::LIST,
                None,
                &[
                    avro::list_row("file:/t/m1", 1),
                    avro::list_row("file:/t/m2", 1),
                ],
            ),
        );
        let first = json!({"snapshot-id": 1, "manifest-list": "file:///t/l1"});
        let second =
            json!({"snapshot-id": 2, "parent-snapshot-id": 1, "manifest-list": "file:/t/l2"});
        let table = |current: i64, snapshots: &[&Value]| {
            md(
                json!({"location": "file:///t", "current-snapshot-id": current,
                "snapshots": snapshots}),
            )
        };
        let location = TableLocation::parse("file:///t").expect("location");
        let got = check(
            &files,
            &location,
            Some(&table(1, &[&first])),
            &table(2, &[&first, &second]),
            Some(1),
            MAX_COMMIT_READ,
        )
        .await;
        assert_eq!(
            got,
            Ok(CommitBytes {
                added: 100 + m2 + l2,
                removed: 10
            })
        );
        assert_eq!(
            files.reads(),
            ["file:///t/l1", "file:///t/l2", "file:///t/m2"]
        );
    }

    #[tokio::test]
    async fn new_snapshots_that_name_each_other_as_parent_are_both_read() {
        let (mut files, old) = table();
        files.manifest("m2", &[(1, "s3://other/x", 1, None)]);
        files.list("l2", &["m2"]);
        files.list("l3", &["m2"]);
        let new = meta(
            1,
            &[
                snapshot(1, None, "l1"),
                snapshot(2, Some(3), "l2"),
                snapshot(3, Some(2), "l3"),
            ],
        );
        assert_eq!(
            run(&files, Some(&old), &new).await,
            Err(outside("s3://other/x"))
        );
    }

    #[tokio::test]
    async fn a_snapshot_added_again_under_a_stored_id_is_checked() {
        let (mut files, old) = table();
        files.manifest("m2", &[(1, "s3://other/x", 1, None)]);
        files.list("l2", &["m2"]);
        for parent in [None, Some(1)] {
            let new = meta(1, &[snapshot(1, parent, "l2")]);
            assert_eq!(
                run(&files, Some(&old), &new).await,
                Err(outside("s3://other/x"))
            );
        }
    }

    #[tokio::test]
    async fn a_chain_of_new_snapshots_reads_each_manifest_once() {
        let (mut files, old) = table();
        let m2 = files.manifest("m2", &[(1, "s3://b/t/d2", 100, None)]);
        // Adds nothing, removes the file the commit itself added and one of a snapshot that is not the current one.
        let m3 = files.manifest(
            "m3",
            &[(2, "s3://b/t/d2", 100, None), (2, "s3://b/t/d1", 10, None)],
        );
        let l2 = files.list("l2", &["m1", "m2"]);
        let l3 = files.list("l3", &["m1", "m2", "m3"]);
        let new = meta(
            3,
            &[
                snapshot(1, None, "l1"),
                snapshot(2, Some(1), "l2"),
                snapshot(3, Some(2), "l3"),
            ],
        );
        assert_eq!(
            run(&files, Some(&old), &new).await,
            Ok(CommitBytes {
                added: 100 + m2 + m3 + l2 + l3,
                removed: 0
            })
        );
        assert_eq!(files.reads(), ["l1", "l2", "m2", "l3", "m3"]);
    }

    #[tokio::test]
    async fn a_register_reads_every_snapshot() {
        let (files, stored) = table();
        let bytes = run(&files, None, &stored).await.expect("passes");
        assert_eq!(files.reads(), ["l1", "m1"]);
        assert!(bytes.added > 10);
    }

    #[tokio::test]
    async fn every_path_of_an_entry_lies_under_the_location() {
        for (status, path, referenced) in [
            (1, "s3://other/x", None),
            (0, "s3://other/x", None),
            (2, "s3://other/x", None),
            (1, "s3://b/t/p.puffin", Some("s3://other/x")),
        ] {
            let (mut files, old) = table();
            files.manifest("m2", &[(status, path, 1, referenced)]);
            files.list("l2", &["m2"]);
            let new = meta(2, &[snapshot(1, None, "l1"), snapshot(2, Some(1), "l2")]);
            assert_eq!(
                run(&files, Some(&old), &new).await,
                Err(outside("s3://other/x")),
                "{status} {path}"
            );
        }
    }

    #[tokio::test]
    async fn a_path_outside_is_never_read() {
        let (mut files, old) = table();
        let new = meta(2, &[snapshot(2, Some(1), "s3://other/l")]);
        assert_eq!(
            run(&files, Some(&old), &new).await,
            Err(outside("s3://other/l"))
        );
        assert_eq!(files.reads(), ["l1"]);
        files.list("l2", &["s3://other/m"]);
        let new = meta(2, &[snapshot(2, Some(1), "l2")]);
        assert_eq!(
            run(&files, Some(&old), &new).await,
            Err(outside("s3://other/m"))
        );
        assert_eq!(files.reads(), ["l1", "l2"]);
    }

    #[tokio::test]
    async fn deletion_vectors_count_their_shared_file_once_and_never_as_removed() {
        let (mut files, old) = table();
        let dv = |status, size, data| (status, "s3://b/t/p.puffin", size, Some(data));
        let m2 = files.manifest(
            "m2",
            &[
                dv(1, 50, "s3://b/t/d1"),
                dv(1, 50, "s3://b/t/d2"),
                (2, "s3://b/t/q.puffin", 40, Some("s3://b/t/d1")),
            ],
        );
        let l2 = files.list("l2", &["m1", "m2"]);
        let new = meta(2, &[snapshot(1, None, "l1"), snapshot(2, Some(1), "l2")]);
        assert_eq!(
            run(&files, Some(&old), &new).await,
            Ok(CommitBytes {
                added: 50 + m2 + l2,
                removed: 0
            })
        );
    }

    #[tokio::test]
    async fn the_metadatas_own_paths_are_checked() {
        let files = Mem::default();
        let with = |key: &str, value: Value| {
            let mut m = meta(-1, &[]);
            m.as_map_mut().insert(key.to_owned(), value);
            m
        };
        let path = |p: &str| json!({"write.data.path": p});
        for ok in ["s3://b/t", "s3a://b/t/", "s3://b/t/data", "s3://b/t/data/"] {
            let m = with("properties", path(ok));
            assert_eq!(
                run(&files, None, &m).await,
                Ok(CommitBytes::default()),
                "{ok}"
            );
        }
        for key in [
            "write.data.path",
            "write.metadata.path",
            "write.object-storage.path",
        ] {
            let m = with("properties", json!({ key: "s3://b/t2/" }));
            assert_eq!(
                run(&files, None, &m).await,
                Err(outside("s3://b/t2/")),
                "{key}"
            );
        }
        let m = with("location", json!("s3://b/u"));
        assert_eq!(run(&files, None, &m).await, Err(outside("s3://b/u")));
        for list in ["statistics", "partition-statistics"] {
            let of = |p: &str| json!([{"statistics-path": p, "file-size-in-bytes": 5}]);
            let m = with(list, of("s3://o/s"));
            assert_eq!(run(&files, None, &m).await, Err(outside("s3://o/s")));
            let m = with(list, of("s3://b/t/s"));
            let added = run(&files, None, &m).await.map(|b| b.added);
            assert_eq!(added, Ok(5));
            // Stored already: not added again.
            let added = run(&files, Some(&m), &m).await.map(|b| b.added);
            assert_eq!(added, Ok(0));
        }
    }

    #[tokio::test]
    async fn what_cannot_be_followed_is_refused() {
        let files = Mem::default();
        for bad in [
            json!({"snapshots": []}),
            json!({"location": "s3://b/t", "snapshots": {}}),
            json!({"location": "s3://b/t", "snapshots": [1]}),
            json!({"location": "s3://b/t", "snapshots": [{"snapshot-id": 1}]}),
            json!({"location": "s3://b/t", "snapshots": [
                {"snapshot-id": 1, "manifest-list": "s3://b/t/l", "manifests": ["s3://o/m"]}]}),
            json!({"location": "s3://b/t", "statistics": [{"snapshot-id": 1}]}),
            json!({"location": "s3://b/t", "properties": {"write.data.path": 1}}),
        ] {
            let got = run(&files, None, &md(bad.clone())).await;
            assert!(
                matches!(got, Err(CheckError::Malformed(_))),
                "{bad}: {got:?}"
            );
        }
        assert_eq!(files.reads(), Vec::<String>::new());
    }

    #[tokio::test]
    async fn the_files_of_one_commit_share_one_bound() {
        let (mut files, old) = table();
        let l1 = files.files.get(&under("l1")).expect("l1").len() as u64;
        let m2 = files.manifest("m2", &[(1, "s3://b/t/d2", 1, None)]);
        let m3 = files.manifest("m3", &[(1, "s3://b/t/d3", 1, None)]);
        let l2 = files.list("l2", &["m1", "m2", "m3"]);
        let new = meta(2, &[snapshot(1, None, "l1"), snapshot(2, Some(1), "l2")]);
        let location = TableLocation::parse("s3://b/t").expect("location");
        // The parent's list counts; `m1`, which it holds, is not read and does not.
        let all = l1 + l2 + m2 + m3;
        let within = check(
            &files,
            &location,
            Some(&old),
            &new,
            old.current_snapshot_id(),
            all,
        )
        .await;
        assert_eq!(within.expect("exactly the bound").added, l2 + m2 + m3 + 2);

        // Every file is far under the bound of one file; only their sum is over.
        for limit in [all - 1, l1 + l2 + m2, l1 + l2, l1, 0] {
            assert_eq!(
                check(
                    &files,
                    &location,
                    Some(&old),
                    &new,
                    old.current_snapshot_id(),
                    limit
                )
                .await,
                Err(CheckError::TooMuch { limit })
            );
        }
        // A refusal stops the reads: `m3` is not asked for once `m2` is over.
        files.reads();
        let over = check(
            &files,
            &location,
            Some(&old),
            &new,
            old.current_snapshot_id(),
            l1 + l2 + m2 - 1,
        )
        .await;
        assert!(over.is_err());
        assert_eq!(files.reads(), ["l1", "l2", "m2"]);
    }

    #[tokio::test]
    async fn an_unreadable_file_is_named() {
        let mut files = Mem::default();
        let new = meta(1, &[snapshot(1, None, "l1")]);
        assert_eq!(
            run(&files, None, &new).await,
            Err(CheckError::Read {
                path: under("l1"),
                source: ReadError::Missing
            })
        );
        files.put("l1", b"not avro".to_vec());
        let got = run(&files, None, &new).await;
        assert!(matches!(&got, Err(CheckError::Manifest { path, .. }) if *path == under("l1")));
        files.list("l1", &["m1"]);
        files.put("m1", b"not avro".to_vec());
        let got = run(&files, None, &new).await;
        assert!(matches!(&got, Err(CheckError::Manifest { path, .. }) if *path == under("m1")));
    }

    #[tokio::test]
    async fn the_manifests_of_a_stored_snapshot_are_counted() {
        let location = TableLocation::parse("s3://b/t").expect("location");
        let mut files = Mem::default();
        files.list("l1", &["m1", "m2", "m3"]);
        let count = async |meta: &TableMetadata, id| {
            manifest_count(Uuid::nil(), &files, &location, meta, id).await
        };

        let stored = meta(1, &[snapshot(1, None, "l1"), snapshot(2, None, "gone")]);
        assert_eq!(count(&stored, 1).await, Ok(3));
        assert!(matches!(
            count(&stored, 2).await,
            Err(CheckError::Read {
                source: ReadError::Missing,
                ..
            })
        ));
        assert!(matches!(
            count(&stored, 9).await,
            Err(CheckError::Malformed(_))
        ));
        let inline = json!({"snapshot-id": 1, "manifests": ["s3://b/t/m1", "s3://b/t/m2"]});
        assert_eq!(count(&meta(1, &[inline]), 1).await, Ok(2));
        files.reads();
        let away = "s3://other/list";
        let elsewhere = meta(1, &[snapshot(1, None, away)]);
        assert_eq!(count(&elsewhere, 1).await, Err(outside(away)));
        assert_eq!(files.reads(), Vec::<String>::new());
    }

    /// Hadoop's `file:/t/l` names the list stored as `file:///t/l`.
    #[tokio::test]
    async fn a_list_with_hadoops_file_path_is_counted() {
        let location = TableLocation::parse("file:///t").expect("location");
        let mut files = Mem::default();
        files.put(
            "file:///t/l",
            avro::file(avro::LIST, None, &[avro::list_row("file:/t/m", 1)]),
        );
        let stored = md(json!({"location": "file:///t", "current-snapshot-id": 1,
            "snapshots": [{"snapshot-id": 1, "manifest-list": "file:/t/l"}]}));
        assert_eq!(
            manifest_count(Uuid::nil(), &files, &location, &stored, 1).await,
            Ok(1)
        );
        assert_eq!(files.reads(), ["file:///t/l"]);
    }

    #[tokio::test]
    async fn one_organisation_leaves_turns_for_the_others() {
        let turns = Turns::new();
        let (a, b) = (Uuid::from_u128(1), Uuid::from_u128(2));
        let now = async |org| {
            let wait = std::time::Duration::from_millis(20);
            tokio::time::timeout(wait, turns.take(org)).await.ok()
        };
        let first = now(a).await;
        let second = now(a).await;
        assert!(first.is_some() && second.is_some());
        assert!(now(a).await.is_none(), "a third turn of one organisation");
        assert!(now(b).await.is_some(), "another one waits for it");
        drop(first);
        assert!(now(a).await.is_some());
        drop(second);
        assert!(now(b).await.is_some());
        assert_eq!(turns.all.available_permits(), COUNTED);
        assert_eq!(turns.orgs.lock().map(|o| o.len()).ok(), Some(1));
    }
}
