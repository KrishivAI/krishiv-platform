// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The logs of job task attempts ([`LogStore`]) in the install's volume store.
//!
//! An attempt's log is a folder of chunks in the workspace's hidden volume `__system_logs`:
//! `<volume>/jobs/<run>/<task>/<repair pass>-<attempt>/<offset of the first byte, 20 digits>`. A chunk is only ever
//! created, so two copies of `platformd` cannot overwrite each other's lines. A workspace whose hidden volumes are
//! not made yet has no logs: its reads are empty and its writes fail, which never fails a task. [`retention`] deletes
//! the logs of old runs.
//!
//! The files a task leaves ([`Results`]) lie beside the chunks as `result-<name>`, and go with them.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use krishiv_platform_api::sandboxes::{RequestedBy, SandboxKey};
use krishiv_platform_catalog::volumes::hidden::WORKSPACE_SCHEMA;
use krishiv_platform_ext::storage::folder::FolderBackend;
use krishiv_platform_ext::storage::{ObjectEntry, Prefix, S3Store, StorageBackend, StorageError};
use krishiv_platform_jobs::sandbox_output;
use krishiv_platform_jobs::scheduler::{AttemptKey, Holder};
use krishiv_platform_jobs::task_log::{Chunk, LogFuture, LogKey, LogStore, LogStoreError, Wrote};
use krishiv_platform_sandbox_backend::{KeptOutput, OutputPiece};
use krishiv_platform_sandboxes::seams::{Results, ResultsUnavailable, SeamFuture};
use krishiv_platform_store::{Store, StoreError};
use krishiv_platform_types::log::Cause;
use krishiv_platform_types::{PlatformId as _, SandboxId};
use krishiv_sandbox_protocol::FileName;

use crate::log_text::log_error;
use crate::s3_transport::StoreTransport;
use crate::serve::log;
use crate::volume_files::VolumeStore;

pub(crate) mod retention;

/// The hidden volume the logs lie in.
const SYSTEM_LOGS: &str = "__system_logs";
/// The most bytes one chunk is read with; the writer's chunks are smaller.
const READ_BYTES: u64 = 1 << 20;
/// The most bytes an attempt's output is read with: its rows are at most 1 MiB, its column names come on top.
const OUTPUT_BYTES: u64 = 8 << 20;
/// The name of an attempt's output in its log's folder.
const OUTPUT: &str = "output.json";
/// What the name of a kept file starts with, so that it is never the name of a chunk or of the output.
const RESULT: &str = "result-";
/// The digits of a chunk's name: every `u64`, so the names sort as the offsets do.
const DIGITS: usize = 20;
/// The volumes remembered before the memory starts anew.
const REMEMBERED: usize = 10_000;
/// The longest the removal of one run's logs from a bucket takes; what is left goes the next time.
const REMOVE_WITHIN: Duration = Duration::from_secs(15);

/// Where the chunks lie.
#[derive(Debug, Clone)]
enum Files {
    Bucket(Box<S3Store<StoreTransport>>),
    Folder(FolderBackend),
}

impl Files {
    fn of(volumes: &VolumeStore) -> Self {
        match volumes {
            VolumeStore::Bucket { store, .. } => Self::Bucket(store.clone()),
            VolumeStore::Folder { backend, .. } => Self::Folder(backend.clone()),
        }
    }

    /// Deletes `folder`, one run's logs. Only a bucket has a time limit: a folder's removal runs on a blocking thread
    /// and would go on after it, when the run's row is no longer locked.
    async fn remove_run(&self, folder: &str) -> Result<(), StorageError> {
        let folder = Prefix::folder(folder)?;
        match self {
            Self::Bucket(store) => {
                match tokio::time::timeout(REMOVE_WITHIN, store.remove_run_logs(&folder)).await {
                    Ok(removed) => removed,
                    Err(_) => Err(StorageError::Io {
                        key: folder.to_string(),
                        source: std::io::ErrorKind::TimedOut.into(),
                    }),
                }
            }
            Self::Folder(backend) => backend.remove_run_logs(&folder).await,
        }
    }
}

/// The logs in the install's volume store.
#[derive(Debug)]
pub(crate) struct VolumeLogs {
    store: Store,
    files: Files,
    /// The folder of each workspace's `__system_logs`; its id never changes while it lives.
    folders: Mutex<HashMap<Holder, String>>,
    /// A workspace without the volume was logged.
    told: AtomicBool,
}

impl VolumeLogs {
    /// The logs in `volumes`; `None` for an install with no store for its volumes.
    pub(crate) fn open(store: &Store, volumes: Option<&VolumeStore>) -> Option<Arc<Self>> {
        let files = Files::of(volumes?);
        Some(Arc::new(Self {
            store: store.clone(),
            files,
            folders: Mutex::default(),
            told: AtomicBool::new(false),
        }))
    }

    /// The folder of the log `key`, ending in `/`; `None` when the workspace has no volume for it.
    async fn folder(&self, key: &LogKey) -> Result<Option<String>, LogStoreError> {
        let known = self
            .folders
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&key.holder)
            .cloned();
        let volume = match known {
            Some(volume) => volume,
            None => match self.volume(key.holder).await {
                Ok(Some(volume)) => volume,
                Ok(None) => return Ok(None),
                Err(e) => return Err(failed("task_log_volume", key, &e)),
            },
        };
        let attempt = &key.attempt;
        Ok(Some(format!(
            "{volume}jobs/{}/{}/{}-{}/",
            attempt.run_id, attempt.task_key, attempt.repair_pass, attempt.attempt
        )))
    }

    async fn volume(&self, holder: Holder) -> Result<Option<String>, StoreError> {
        let mut tx = self
            .store
            .workspace(holder.org_id, holder.workspace_id)
            .await?;
        let found: Option<String> = sqlx::query_scalar(
            "SELECT v.location FROM volumes v \
             JOIN objects o ON (o.org_id, o.workspace_id, o.id) = (v.org_id, v.workspace_id, v.object_id) \
             JOIN schemas s ON (s.org_id, s.workspace_id, s.id) = (o.org_id, o.workspace_id, o.schema_id) \
             JOIN catalogs c ON (c.org_id, c.workspace_id, c.id) = (s.org_id, s.workspace_id, s.catalog_id) \
             WHERE o.name = $1 AND o.kind = 'volume' AND o.deleted_at IS NULL \
               AND s.name = $2 AND c.kind = 'system' AND c.deleted_at IS NULL",
        )
        .bind(SYSTEM_LOGS)
        .bind(WORKSPACE_SCHEMA)
        .fetch_optional(&mut *tx)
        .await?;
        tx.commit().await?;
        if let Some(folder) = &found {
            let mut folders = self.folders.lock().unwrap_or_else(PoisonError::into_inner);
            if folders.len() >= REMEMBERED {
                folders.clear();
            }
            folders.insert(holder, folder.clone());
        }
        Ok(found)
    }

    async fn list(&self, folder: &str) -> Result<Vec<ObjectEntry>, StorageError> {
        let folder = Prefix::folder(folder)?;
        match &self.files {
            Files::Bucket(store) => store.list(&folder).await,
            Files::Folder(backend) => backend.list(&folder).await,
        }
    }

    async fn get(&self, path: &str, most: u64) -> Result<Vec<u8>, StorageError> {
        let path = Prefix::key(path)?;
        match &self.files {
            Files::Bucket(store) => store.read(&path, most).await,
            Files::Folder(backend) => backend.read(&path, most).await,
        }
    }

    async fn put(&self, path: &str, body: Vec<u8>) -> Result<(), StorageError> {
        let path = Prefix::key(path)?;
        match &self.files {
            Files::Bucket(store) => store.put_log_chunk(&path, body).await,
            Files::Folder(backend) => backend.put_log_chunk(&path, body).await,
        }
    }
}

impl LogStore for VolumeLogs {
    fn chunks<'a>(&'a self, key: &'a LogKey) -> LogFuture<'a, Vec<Chunk>> {
        Box::pin(async move {
            let Some(folder) = self.folder(key).await? else {
                return Ok(Vec::new());
            };
            let listed = self
                .list(&folder)
                .await
                .map_err(|e| failed("task_log_list", key, &e))?;
            let mut chunks: Vec<Chunk> = listed
                .iter()
                .filter_map(|entry| {
                    Some(Chunk {
                        start: start_of(entry.key.strip_prefix(&folder)?)?,
                        size: entry.size,
                    })
                })
                .collect();
            chunks.sort_unstable_by_key(|c| c.start);
            Ok(chunks)
        })
    }

    fn read<'a>(&'a self, key: &'a LogKey, start: u64) -> LogFuture<'a, Vec<u8>> {
        Box::pin(async move {
            let Some(folder) = self.folder(key).await? else {
                return Err(LogStoreError(no_volume()));
            };
            self.get(&chunk_path(&folder, start), READ_BYTES)
                .await
                .map_err(|e| failed("task_log_read", key, &e))
        })
    }

    fn write<'a>(&'a self, key: &'a LogKey, start: u64, body: Vec<u8>) -> LogFuture<'a, Wrote> {
        Box::pin(async move {
            let Some(folder) = self.folder(key).await? else {
                if !self.told.swap(true, Ordering::Relaxed) {
                    log(
                        "task_log_volume",
                        &format!("workspace {}: {}", key.holder.workspace_id, no_volume()),
                    );
                }
                return Err(LogStoreError(no_volume()));
            };
            match self.put(&chunk_path(&folder, start), body).await {
                Ok(()) => Ok(Wrote::Written),
                Err(StorageError::AlreadyExists { .. }) => Ok(Wrote::Exists),
                Err(e) => Err(failed("task_log_write", key, &e)),
            }
        })
    }

    fn write_output<'a>(&'a self, key: &'a LogKey, body: Vec<u8>) -> LogFuture<'a, Wrote> {
        Box::pin(async move {
            let Some(folder) = self.folder(key).await? else {
                return Err(LogStoreError(no_volume()));
            };
            match self.put(&format!("{folder}{OUTPUT}"), body).await {
                Ok(()) => Ok(Wrote::Written),
                Err(StorageError::AlreadyExists { .. }) => Ok(Wrote::Exists),
                Err(e) => Err(failed("task_output_write", key, &e)),
            }
        })
    }

    fn read_output<'a>(&'a self, key: &'a LogKey) -> LogFuture<'a, Option<Vec<u8>>> {
        Box::pin(async move {
            let Some(folder) = self.folder(key).await? else {
                return Ok(None);
            };
            match self.get(&format!("{folder}{OUTPUT}"), OUTPUT_BYTES).await {
                Ok(body) => Ok(Some(body)),
                Err(StorageError::NotFound { .. }) => Ok(None),
                Err(e) => Err(failed("task_output_read", key, &e)),
            }
        })
    }

    fn read_result<'a>(
        &'a self,
        key: &'a LogKey,
        name: &'a FileName,
        most: u64,
    ) -> LogFuture<'a, Option<Vec<u8>>> {
        Box::pin(async move {
            let recorded = self
                .recorded(key, name)
                .await
                .map_err(|e| failed("task_result_read", key, &e))?;
            if !recorded {
                return Ok(None);
            }
            let Some(folder) = self.folder(key).await? else {
                return Ok(None);
            };
            let at = format!("{folder}{RESULT}{}", name.as_str());
            match self.get(&at, most).await {
                Ok(body) => Ok(Some(body)),
                Err(StorageError::NotFound { .. } | StorageError::TooLargeToRead { .. }) => {
                    Ok(None)
                }
                Err(e) => Err(failed("task_result_read", key, &e)),
            }
        })
    }
}

impl VolumeLogs {
    /// Whether the sandbox of the attempt of `key` is recorded to have left the file `name`. A file in the store alone
    /// says nothing: a write that was given up on can land there later.
    async fn recorded(&self, key: &LogKey, name: &FileName) -> Result<bool, StoreError> {
        let Holder {
            org_id,
            workspace_id,
        } = key.holder;
        let attempt = &key.attempt;
        let (Ok(repair_pass), Ok(number)) = (
            i32::try_from(attempt.repair_pass),
            i32::try_from(attempt.attempt),
        ) else {
            return Ok(false);
        };
        let mut tx = self.store.workspace(org_id, workspace_id).await?;
        let reference: Option<Option<String>> = sqlx::query_scalar(
            "SELECT executor_ref FROM task_attempts WHERE org_id = $1 AND workspace_id = $2 \
             AND run_id = $3 AND task_key = $4 AND repair_pass = $5 AND attempt = $6",
        )
        .bind(org_id)
        .bind(workspace_id)
        .bind(attempt.run_id)
        .bind(&attempt.task_key)
        .bind(repair_pass)
        .bind(number)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(sandbox) = reference
            .flatten()
            .and_then(|r| r.parse::<SandboxId>().ok())
        else {
            return Ok(false);
        };
        Ok(sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM sandboxes WHERE org_id = $1 AND workspace_id = $2 \
             AND id = $3 AND $4 = ANY (results_kept))",
        )
        .bind(org_id)
        .bind(workspace_id)
        .bind(sandbox.as_uuid())
        .bind(name.as_str())
        .fetch_one(&mut *tx)
        .await?)
    }

    /// Keeps [`retention`] from the run of `key` for the next hour; `false` when its logs are deleted already, or the
    /// run is.
    ///
    /// A mark and not a lock: a write that was given up on can still reach the store later, and what it leaves there
    /// must be found by a deletion that comes after it. Nothing deletes the logs of a run that goes on or ended just
    /// now (`[jobs] log_retention_days` is at least 1), so only an older one is marked.
    async fn keep_run(&self, key: &LogKey) -> Result<bool, StoreError> {
        let Holder {
            org_id,
            workspace_id,
        } = key.holder;
        let mut tx = self.store.workspace(org_id, workspace_id).await?;
        let old: Option<bool> = sqlx::query_scalar(
            "SELECT coalesce(ended_at < now() - interval '1 hour', false) FROM runs \
             WHERE org_id = $1 AND workspace_id = $2 AND id = $3 AND logs_removed_at IS NULL",
        )
        .bind(org_id)
        .bind(workspace_id)
        .bind(key.attempt.run_id)
        .fetch_optional(&mut *tx)
        .await?;
        match old {
            None => return Ok(false),
            Some(false) => return Ok(true),
            Some(true) => {}
        }
        // Waits for a deletion that goes on, and then finds the logs deleted.
        let marked = sqlx::query(
            "UPDATE runs SET logs_late_at = clock_timestamp() \
             WHERE org_id = $1 AND workspace_id = $2 AND id = $3 AND logs_removed_at IS NULL",
        )
        .bind(org_id)
        .bind(workspace_id)
        .bind(key.attempt.run_id)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        tx.commit().await?;
        Ok(marked > 0)
    }
}

/// The files a task leaves and what it prints: written once, by the sandbox manager.
impl Results for VolumeLogs {
    fn keep<'a>(
        &'a self,
        sandbox: SandboxKey,
        requested_by: &'a RequestedBy,
        name: &'a FileName,
        content: Vec<u8>,
    ) -> SeamFuture<'a, (), ResultsUnavailable> {
        Box::pin(async move {
            let unavailable = |why: &'static str| ResultsUnavailable(Cause::new(why));
            let key = log_key(sandbox, requested_by).ok_or_else(not_of_a_task)?;
            let folder = self
                .folder(&key)
                .await
                .map_err(|_| unavailable("its volume was not found out"))?
                .ok_or_else(|| unavailable("the workspace has no volume for it"))?;
            // Before the write: the deletion of old logs then comes after it, however late it lands.
            let there = self
                .keep_run(&key)
                .await
                .map_err(|_| unavailable("its run was not found out"))?;
            if !there {
                return Err(unavailable("the logs of its run are deleted"));
            }
            let path = format!("{folder}{RESULT}{}", name.as_str());
            match self.put(&path, content).await {
                Ok(()) | Err(StorageError::AlreadyExists { .. }) => Ok(()),
                Err(e) => {
                    // The error's own text names the file, which is the customer's word.
                    log(
                        "task_result_write",
                        &format!("{}: {}", key.attempt.run_id, nameless(&e)),
                    );
                    Err(unavailable("its volume did not take it"))
                }
            }
        })
    }

    fn output_end<'a>(
        &'a self,
        sandbox: SandboxKey,
        requested_by: &'a RequestedBy,
    ) -> SeamFuture<'a, KeptOutput, ResultsUnavailable> {
        Box::pin(async move {
            let key = log_key(sandbox, requested_by).ok_or_else(not_of_a_task)?;
            // The store has logged why.
            sandbox_output::end_of(self, &key)
                .await
                .map_err(|_| ResultsUnavailable(Cause::new("its log was not read")))
        })
    }

    fn append_output<'a>(
        &'a self,
        sandbox: SandboxKey,
        requested_by: &'a RequestedBy,
        from: &'a KeptOutput,
        piece: &'a OutputPiece,
    ) -> SeamFuture<'a, Option<KeptOutput>, ResultsUnavailable> {
        Box::pin(async move {
            let key = log_key(sandbox, requested_by).ok_or_else(not_of_a_task)?;
            let kept = self
                .keep_run(&key)
                .await
                .map_err(|_| ResultsUnavailable(Cause::new("its run was not found out")))?;
            if !kept {
                // Nothing would delete it any more. The log takes no more, so the manager stops asking.
                return Ok(Some(KeptOutput {
                    full: true,
                    ..from.clone()
                }));
            }
            sandbox_output::append(self, &key, from, piece)
                .await
                .map_err(|_| ResultsUnavailable(Cause::new("its log did not take it")))
        })
    }
}

fn not_of_a_task() -> ResultsUnavailable {
    ResultsUnavailable(Cause::new("the sandbox is not of a task"))
}

/// The log of the attempt `requested_by` names; `None` when it names none.
fn log_key(sandbox: SandboxKey, requested_by: &RequestedBy) -> Option<LogKey> {
    let (run_id, task_key, repair_pass, attempt) = match requested_by {
        RequestedBy::Run {
            run,
            task,
            repair_pass,
            attempt,
            ..
        } => (*run, task, *repair_pass, *attempt),
        RequestedBy::Route { attempt: of, .. } => (of.run, &of.task, of.repair_pass, of.attempt),
        RequestedBy::Notebook(_)
        | RequestedBy::GitOperation { .. }
        | RequestedBy::Ingest { .. } => return None,
    };
    Some(LogKey {
        holder: Holder {
            org_id: sandbox.org.as_uuid(),
            workspace_id: sandbox.workspace.as_uuid(),
        },
        attempt: AttemptKey {
            run_id: run_id.as_uuid(),
            task_key: task_key.clone(),
            repair_pass,
            attempt,
        },
    })
}

fn chunk_path(folder: &str, start: u64) -> String {
    format!("{folder}{start:0DIGITS$}")
}

/// The offset a chunk's name says; `None` for a name the writer does not make.
fn start_of(name: &str) -> Option<u64> {
    (name.len() == DIGITS && name.bytes().all(|b| b.is_ascii_digit()))
        .then(|| name.parse().ok())
        .flatten()
}

fn no_volume() -> String {
    format!("the workspace has no {SYSTEM_LOGS} volume")
}

/// Logs what failed, with its run, and answers it without the store's details.
fn failed(event: &str, key: &LogKey, error: &(dyn std::error::Error + 'static)) -> LogStoreError {
    log_error(event, Some(&key.attempt.run_id.to_string()), error);
    LogStoreError(event.to_owned())
}

/// What kind of failure `error` is, without the key it is about.
fn nameless(error: &StorageError) -> String {
    match error {
        StorageError::Io { source, .. } => format!("storage I/O failed: {}", source.kind()),
        StorageError::Refused { status, .. } => format!("the store refused it: HTTP {status}"),
        StorageError::WriteTimeout { .. } | StorageError::KeyTimeout { .. } => {
            "the store did not answer in time".to_owned()
        }
        StorageError::WriteUnknown { source, .. } => {
            format!("it may or may not have been written: {}", nameless(source))
        }
        StorageError::BadResponse { .. } => "the store's answer cannot be read".to_owned(),
        StorageError::InvalidPrefix { .. } | StorageError::PrefixTooLong { .. } => {
            "its path is not valid".to_owned()
        }
        _ => "the store failed".to_owned(),
    }
}

#[cfg(test)]
mod tests;
