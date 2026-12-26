// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The activity spool: rows the role has answered for and `platformd` has not yet written, in
//! append-only segment files, `<dir>/<org>/<workspace>/<seq>.jsonl`. A segment is removed only after `platformd`
//! accepted its rows, and the writer is idempotent, so a row is delivered again rather than lost. One process writes
//! a directory (a file lock). Each workspace has its own share: one that fills it has its own calls refused.
//!
//! Refusals are counted in memory, one row per principal, tool, reason and minute, and join the files when the minute
//! is over; a role that stops inside that minute loses those counts.

use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::future::Future;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};

use jiff::Timestamp;
use krishiv_platform_agent::activity::{AgentActivity, RefusalKey};
use krishiv_platform_types::{ApiError, ErrorCode};
use serde_json::Value;

/// The bytes a workspace may hold in the spool by default.
pub const DEFAULT_SHARE: u64 = 64 * 1024 * 1024;
/// A segment past this is closed, which bounds one delivery's body.
const SEGMENT_BYTES: u64 = 512 * 1024;

/// Where delivered rows go: `platformd`'s activity route.
pub trait ActivitySink: Send + Sync {
    /// Writes `rows` of one workspace, all or none.
    fn deliver(
        &self,
        org_id: String,
        workspace_id: String,
        rows: Vec<Value>,
    ) -> impl Future<Output = Result<(), ApiError>> + Send;
}

/// The organization and the workspace a row belongs to.
type Owner = (String, String);

#[derive(Debug, Default)]
struct Segments {
    /// The segment new rows go to.
    open: u64,
    open_bytes: u64,
    bytes: u64,
}

#[derive(Debug, Default)]
struct Inner {
    workspaces: HashMap<Owner, Segments>,
    refusals: HashMap<(Owner, RefusalKey), AgentActivity>,
}

/// Where rows the writer will never take are kept, in the workspace's directory. They do not count against its share.
const REJECTED: &str = "rejected.jsonl";

/// Whether the writer refused the rows themselves, so that sending them again cannot help.
fn refused_for_good(error: &ApiError) -> bool {
    matches!(error.status(), 400 | 422)
}

/// Delivers one segment's rows. A batch is written whole or not at all, so one the writer refuses for good is sent
/// again row by row; the rows it still refuses are set aside in [`REJECTED`] and the rest go through.
async fn send(
    sink: &impl ActivitySink,
    owner: &Owner,
    dir: &Path,
    rows: Vec<Value>,
) -> Result<(), ApiError> {
    match sink
        .deliver(owner.0.clone(), owner.1.clone(), rows.clone())
        .await
    {
        Err(error) if refused_for_good(&error) => {}
        other => return other,
    }
    for row in rows {
        match sink
            .deliver(owner.0.clone(), owner.1.clone(), vec![row.clone()])
            .await
        {
            Err(error) if refused_for_good(&error) => {
                tracing::error!(
                    workspace_id = %owner.1,
                    cause = error.message(),
                    "an agent activity record was refused and set aside"
                );
                set_aside(dir, &row).map_err(|_| {
                    ApiError::new(ErrorCode::Internal, "A refused record could not be kept.")
                })?;
            }
            other => other?,
        }
    }
    Ok(())
}

fn set_aside(dir: &Path, row: &Value) -> io::Result<()> {
    let mut line = serde_json::to_vec(row)?;
    line.push(b'\n');
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join(REJECTED))?;
    file.write_all(&line)?;
    file.sync_all()?;
    sync_dir(dir)
}

/// The spool of one role process.
#[derive(Debug)]
pub struct Spool {
    dir: PathBuf,
    share: u64,
    inner: Mutex<Inner>,
    _lock: File,
}

/// An id as a directory name: never a path out of the spool.
fn directory_name(id: &str) -> io::Result<&str> {
    let plain = !id.is_empty()
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
    plain
        .then_some(id)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "not an id"))
}

fn segment(dir: &Path, seq: u64) -> PathBuf {
    dir.join(format!("{seq:020}.jsonl"))
}

fn sync_dir(dir: &Path) -> io::Result<()> {
    File::open(dir)?.sync_all()
}

/// Makes `dir`, two levels below `root`, and syncs the directories that gained an entry.
fn make_dirs(root: &Path, dir: &Path) -> io::Result<()> {
    if dir.is_dir() {
        return Ok(());
    }
    fs::create_dir_all(dir)?;
    let synced = dir
        .parent()
        .map_or(Ok(()), sync_dir)
        .and_then(|()| sync_dir(root));
    // A directory whose entry may not be on disk is made again by the next call.
    synced.inspect_err(|_| {
        let _ = fs::remove_dir(dir);
    })
}

/// The segments of one workspace's directory, oldest first, with their sizes.
fn segments_in(dir: &Path) -> io::Result<Vec<(u64, u64)>> {
    let mut found = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let seq = name
            .to_str()
            .and_then(|n| n.strip_suffix(".jsonl"))
            .and_then(|n| n.parse().ok());
        if let Some(seq) = seq {
            found.push((seq, entry.metadata()?.len()));
        }
    }
    found.sort_unstable();
    Ok(found)
}

fn subdirectories(dir: &Path) -> io::Result<Vec<String>> {
    let mut names = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        if entry.file_type()?.is_dir()
            && let Ok(name) = entry.file_name().into_string()
        {
            names.push(name);
        }
    }
    Ok(names)
}

impl Spool {
    /// Opens the spool at `dir`, making it, with `share` bytes for each workspace. What a stopped process left there
    /// is delivered by this one.
    ///
    /// # Errors
    /// The directory cannot be made or read, or another process holds it.
    pub fn open(dir: &Path, share: u64) -> io::Result<Self> {
        fs::create_dir_all(dir)?;
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(dir.join("lock"))?;
        lock.try_lock()
            .map_err(|_| io::Error::other("another process holds the activity spool"))?;
        let mut inner = Inner::default();
        for org in subdirectories(dir)? {
            for workspace in subdirectories(&dir.join(&org))? {
                let found = segments_in(&dir.join(&org).join(&workspace))?;
                let state = Segments {
                    open: found.last().map_or(0, |(seq, _)| seq + 1),
                    open_bytes: 0,
                    bytes: found.iter().map(|(_, len)| len).sum(),
                };
                inner.workspaces.insert((org.clone(), workspace), state);
            }
        }
        Ok(Self {
            dir: dir.to_owned(),
            share,
            inner: Mutex::new(inner),
            _lock: lock,
        })
    }

    fn inner(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn workspace_dir(&self, owner: &Owner) -> io::Result<PathBuf> {
        Ok(self
            .dir
            .join(directory_name(&owner.0)?)
            .join(directory_name(&owner.1)?))
    }

    /// Whether the workspace is under its share; a call of one that is not is refused before it runs.
    #[must_use]
    pub fn has_room(&self, org_id: &str, workspace_id: &str) -> bool {
        let owner = (org_id.to_owned(), workspace_id.to_owned());
        self.inner()
            .workspaces
            .get(&owner)
            .is_none_or(|s| s.bytes < self.share)
    }

    /// The bytes waiting for delivery.
    #[must_use]
    pub fn bytes(&self) -> u64 {
        self.inner().workspaces.values().map(|s| s.bytes).sum()
    }

    /// Appends one row and syncs it. The share is not checked here: a call that ran is always recorded.
    ///
    /// # Errors
    /// The file cannot be written.
    pub fn append(&self, org_id: &str, workspace_id: &str, row: &AgentActivity) -> io::Result<()> {
        let owner = (org_id.to_owned(), workspace_id.to_owned());
        let dir = self.workspace_dir(&owner)?;
        let mut line = serde_json::to_vec(row)?;
        line.push(b'\n');
        let len = line.len() as u64;
        let mut inner = self.inner();
        let state = inner.workspaces.entry(owner).or_default();
        if state.open_bytes >= SEGMENT_BYTES {
            state.open += 1;
            state.open_bytes = 0;
        }
        make_dirs(&self.dir, &dir)?;
        let path = segment(&dir, state.open);
        let new = !path.exists();
        let mut file = OpenOptions::new().create(true).append(true).open(path)?;
        let before = file.metadata()?.len();
        let mut written = file.write_all(&line).and_then(|()| file.sync_data());
        if new {
            // A new file is durable only once its directory is.
            written = written.and_then(|()| sync_dir(&dir));
        }
        if written.is_err() {
            // A part of a line may be there: the next row starts in a new file.
            state.open_bytes = SEGMENT_BYTES;
            // What reached the file is delivered later, so it counts against the share.
            state.bytes += file
                .metadata()
                .map_or(len, |m| m.len().saturating_sub(before));
        } else {
            state.open_bytes += len;
            state.bytes += len;
        }
        written
    }

    /// Counts one refusal; `row` is kept if it is the first of its `key`.
    pub fn refused(&self, org_id: &str, workspace_id: &str, key: RefusalKey, row: AgentActivity) {
        let owner = (org_id.to_owned(), workspace_id.to_owned());
        let mut inner = self.inner();
        let counted = inner.refusals.entry((owner, key)).or_insert(row);
        counted.refusal_count = Some(counted.refusal_count.map_or(1, |n| n + 1));
    }

    /// Appends the refusal rows of minutes before `now`'s. One that cannot be written stays counted.
    fn flush_refusals(&self, now: Timestamp) {
        let minute = now.as_second().div_euclid(60);
        let over: Vec<_> = {
            let mut inner = self.inner();
            let keys: Vec<_> = inner
                .refusals
                .keys()
                .filter(|(_, key)| key.minute < minute)
                .cloned()
                .collect();
            keys.into_iter()
                .filter_map(|k| inner.refusals.remove(&k).map(|row| (k, row)))
                .collect()
        };
        for ((owner, key), row) in over {
            if self.append(&owner.0, &owner.1, &row).is_err() {
                self.inner().refusals.insert((owner, key), row);
            }
        }
    }

    /// Sends what waits to `sink`, oldest segment first. A workspace whose delivery fails keeps its rows for the next
    /// call; the others go on. Returns the first failure.
    ///
    /// # Errors
    /// The sink's refusal, after every workspace had its turn.
    pub async fn deliver(&self, sink: &impl ActivitySink, now: Timestamp) -> Result<(), ApiError> {
        self.flush_refusals(now);
        // Close each open segment, so what is read here no longer grows.
        let waiting: Vec<(Owner, u64)> = self
            .inner()
            .workspaces
            .iter_mut()
            .filter(|(_, s)| s.bytes > 0)
            .map(|(owner, s)| {
                if s.open_bytes > 0 {
                    s.open += 1;
                    s.open_bytes = 0;
                }
                (owner.clone(), s.open)
            })
            .collect();
        let mut first = Ok(());
        for (owner, open) in waiting {
            let Ok(dir) = self.workspace_dir(&owner) else {
                continue;
            };
            for (seq, len) in segments_in(&dir).unwrap_or_default() {
                if seq >= open {
                    break;
                }
                let path = segment(&dir, seq);
                let Ok(text) = fs::read(&path) else {
                    break;
                };
                // A line cut by a crash was never answered for.
                let rows: Vec<Value> = text
                    .split(|b| *b == b'\n')
                    .filter_map(|line| serde_json::from_slice(line).ok())
                    .collect();
                if !rows.is_empty()
                    && let Err(error) = send(sink, &owner, &dir, rows).await
                {
                    first = first.and(Err(error));
                    break;
                }
                if fs::remove_file(&path).is_ok()
                    && let Some(state) = self.inner().workspaces.get_mut(&owner)
                {
                    state.bytes = state.bytes.saturating_sub(len);
                }
            }
        }
        first
    }
}
