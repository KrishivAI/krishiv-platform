// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The loop that clears the workspaces' `.load/` folders: every [`PERIOD`] it removes the pins and scratch folders
//! ([`super::load_copy`]) whose load is over, workspace by workspace, under a queue lease on [`TASK`] (like
//! [`super::staging_sweep`]).
//!
//! A load, a preview too, reads its own copy and removes it; this finds what a stopped process left or a failed
//! removal. Something goes when its operation is older than [`KEEP`] (by the time in the operation's id) and is not
//! pending or running, or has no row. The copy of an `ingest` task has the id of its statement, which counts the
//! same way. A name that is not an id is left alone and counted.
//!
//! The scratch folders are on a local disk, so the pass sees those of the process that holds the lease: every
//! `platformd` that runs loads must have the same managed root, as the `local` compute backend needs anyway.

use std::collections::HashSet;
use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use jiff::{SignedDuration, Timestamp};
use krishiv_platform_ext::storage::folder::scratch::ScratchFolders;
use krishiv_platform_ext::storage::{Prefix, StorageBackend, StorageError};
use krishiv_platform_store::clock::Clock;
use krishiv_platform_store::{Store, StoreError};
use uuid::Uuid;

use super::load_copy::{self, LoadAt, LoadCopyError, PIN_END};
use super::sweep_lease::SweepLease;

/// The loop's row in `queue_tasks`.
pub const TASK: &str = "catalog.load_sweep";

/// How long after a finished pass the next one is due.
pub const PERIOD: SignedDuration = SignedDuration::from_hours(1);

/// How old an operation is before its files may go; no load uses the copy of another.
pub const KEEP: SignedDuration = SignedDuration::from_hours(1);

/// A workspace whose `.load/` folder was not cleared; the next pass tries it again.
#[derive(Debug)]
pub struct UnsweptLoads {
    /// Its organization.
    pub org_id: Uuid,
    /// The workspace.
    pub workspace_id: Uuid,
    /// How many removals failed; 0 when `error` stopped the workspace's sweep.
    pub failed: u64,
    /// What stopped the workspace's sweep, or its last failed removal.
    pub error: LoadCopyError,
}

/// What one pass did.
#[derive(Debug, Default)]
pub struct LoadPass {
    /// Nothing was due, or another worker holds the lease: nothing was run.
    pub standby: bool,
    /// The lease went to another worker during the pass, which stopped there.
    pub lost: bool,
    /// Pins and scratch folders removed.
    pub removed: u64,
    /// Names in the folders that no load made, left alone.
    pub foreign: u64,
    /// The workspaces with files left that should have gone.
    pub unswept: Vec<UnsweptLoads>,
}

/// What one workspace's sweep did.
#[derive(Debug, Default)]
struct Swept {
    removed: u64,
    foreign: u64,
    failed: u64,
    error: Option<LoadCopyError>,
}

/// The load sweep of one process.
pub struct LoadSweep<B> {
    store: Store,
    clock: Arc<dyn Clock>,
    backend: Arc<B>,
    scratch: ScratchFolders,
    lease: SweepLease,
    tick: Duration,
}

impl<B> fmt::Debug for LoadSweep<B> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LoadSweep")
            .field("holder", &self.lease.holder)
            .field("lease", &self.lease.lease)
            .field("tick", &self.tick)
            .finish_non_exhaustive()
    }
}

/// The operation of an entry's name: a `UUIDv7` in its one written form.
fn operation_of(name: &str) -> Option<(Uuid, Timestamp)> {
    let id = Uuid::try_parse(name).ok()?;
    if id.get_version_num() != 7 || id.to_string() != name {
        return None;
    }
    let (secs, nanos) = id.get_timestamp()?.to_unix();
    let made = Timestamp::new(i64::try_from(secs).ok()?, i32::try_from(nanos).ok()?).ok()?;
    Some((id, made))
}

impl<B: StorageBackend> LoadSweep<B> {
    /// The default lease.
    pub const LEASE: SignedDuration = SignedDuration::from_secs(30);
    /// The default tick: how often the loop asks whether a pass is due.
    pub const TICK: Duration = Duration::from_mins(1);

    /// A sweep over the pins in `backend` and the folders in `scratch`; `holder` names this worker in the lease (a
    /// fresh id per process run).
    #[must_use]
    pub fn new(
        store: Store,
        clock: Arc<dyn Clock>,
        backend: Arc<B>,
        scratch: ScratchFolders,
        holder: Uuid,
    ) -> Self {
        let lease = SweepLease::new(
            store.clone(),
            Arc::clone(&clock),
            TASK,
            PERIOD,
            holder,
            Self::LEASE,
        );
        Self {
            store,
            clock,
            backend,
            scratch,
            lease,
            tick: Self::TICK,
        }
    }

    /// Makes the loop's queue row if it is missing. Call it once, before the first pass.
    ///
    /// # Errors
    /// The database.
    pub async fn start(&self) -> Result<(), StoreError> {
        self.lease.register().await
    }

    /// When a pass is due, sweeps the `.load/` folders of every workspace, one after the other.
    ///
    /// # Errors
    /// The database; a workspace's failure is in the pass instead.
    pub async fn pass(&self) -> Result<LoadPass, StoreError> {
        let mut pass = LoadPass::default();
        let Some((mut tx, claim)) = self.lease.claim().await? else {
            pass.standby = true;
            return Ok(pass);
        };
        let workspaces: Vec<(Uuid, Uuid)> =
            sqlx::query_as("SELECT org_id, id FROM workspaces ORDER BY org_id, id")
                .fetch_all(&mut *tx)
                .await?;
        let mut held = self.lease.held(tx, claim).await?;
        for (org_id, workspace_id) in workspaces {
            let Some(swept) = held.during(self.workspace(org_id, workspace_id)).await? else {
                pass.lost = true;
                return Ok(pass);
            };
            let swept = swept.unwrap_or_else(|e| Swept {
                error: Some(e),
                ..Swept::default()
            });
            pass.removed += swept.removed;
            pass.foreign += swept.foreign;
            if let Some(error) = swept.error {
                pass.unswept.push(UnsweptLoads {
                    org_id,
                    workspace_id,
                    failed: swept.failed,
                    error,
                });
            }
        }
        pass.lost = !held.finish().await?;
        Ok(pass)
    }

    /// Clears one workspace's pins and scratch folders.
    async fn workspace(&self, org_id: Uuid, workspace_id: Uuid) -> Result<Swept, LoadCopyError> {
        let mut swept = Swept::default();
        let folder = load_copy::loads_folder(org_id, workspace_id)?;
        // On a folder store the pins and the scratch folders are in one folder, and the listing goes into the scratch
        // folders: a key with a further `/` is one of theirs, and a `.pin` among the names is a pin.
        let entries = self.backend.list(&folder).await?;
        let pins = entries
            .iter()
            .filter_map(|entry| entry.key.strip_prefix(folder.as_str()))
            .filter(|name| !name.contains('/'))
            .map(|name| (name.strip_suffix(PIN_END).unwrap_or(name), name));
        let names = self.scratch.names(&folder).await?;
        let folders = names
            .iter()
            .filter(|name| !name.ends_with(PIN_END))
            .map(|name| (name.as_str(), ""));

        let before = self.clock.now() - KEEP;
        let mut old = Vec::new();
        for (id, pin) in pins.chain(folders) {
            match operation_of(id) {
                Some((id, made)) if made < before => old.push((id, !pin.is_empty())),
                Some(_) => {}
                None => swept.foreign += 1,
            }
        }
        if old.is_empty() {
            return Ok(swept);
        }
        let ids: Vec<Uuid> = old.iter().map(|(id, _)| *id).collect();
        let mut tx = self.store.workspace(org_id, workspace_id).await?;
        let live: HashSet<Uuid> = sqlx::query_scalar(
            "SELECT id FROM operations WHERE id = ANY($1) AND state IN ('pending', 'running')
             UNION
             SELECT id FROM console_statements WHERE id = ANY($1) AND state IN ('pending', 'running')",
        )
        .bind(&ids)
        .fetch_all(&mut *tx)
        .await?
        .into_iter()
        .collect();
        tx.commit().await?;
        for (operation_id, pin) in old {
            if live.contains(&operation_id) {
                continue;
            }
            let at = LoadAt {
                org_id,
                workspace_id,
                operation_id,
            };
            match self.clear(&at, pin).await {
                Ok(()) => swept.removed += 1,
                Err(e) => {
                    swept.failed += 1;
                    swept.error = Some(e.into());
                }
            }
        }
        Ok(swept)
    }

    async fn clear(&self, at: &LoadAt, pin: bool) -> Result<(), StorageError> {
        if pin {
            let key: Prefix = at.pin()?;
            self.backend.delete(&key).await
        } else {
            load_copy::remove(&self.scratch, at).await
        }
    }

    /// Runs passes until it is dropped: one at once, then one each tick that finds a pass due. Dropped during a pass it
    /// stops where it is; the lease lapses and the next pass goes on. `on_pass` sees every pass or its error (the
    /// caller logs).
    pub async fn run<F>(&self, mut on_pass: F)
    where
        F: FnMut(Result<LoadPass, StoreError>),
    {
        loop {
            on_pass(self.pass().await);
            tokio::time::sleep(self.tick).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_operations_own_id_is_an_operation() {
        // 2024-01-01T00:00:00Z, in milliseconds, in the first 48 bits.
        let id = "018cc251-f400-7000-8000-000000000000";
        assert_eq!(
            operation_of(id).map(|(id, made)| (id.to_string(), made.to_string())),
            Some((id.to_owned(), "2024-01-01T00:00:00Z".to_owned()))
        );
        for other in [
            "018CC251-F400-7000-8000-000000000000",
            "018cc251f40070008000000000000000",
            "018cc251-f400-4000-8000-000000000000",
            "018cc251-f400-7000-8000-000000000000.pin",
            "",
            "..",
        ] {
            assert_eq!(operation_of(other), None, "{other}");
        }
    }
}
