// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Rights that were taken away: which sandboxes stop at once, and which must ask for their identity again.
//!
//! Every manager reads the events for itself, because each holds its own [`Renewals`]. A principal that is gone has
//! its sandboxes stopped here. For any other lost right only the identity directory knows who may go on: the sandbox
//! loses its place in `Renewals`, its next look asks for new files, and a refusal stops it. So a missed event costs
//! time, never a right: the files are renewed every few minutes without one.

use std::collections::HashMap;
use std::fmt;
use std::sync::{Mutex, MutexGuard, PoisonError};

use jiff::Timestamp;
use krishiv_platform_api::sandboxes::StopReason;
use krishiv_platform_store::StoreError;
use krishiv_platform_types::{ComputeId, PlatformId, Revocation, SandboxId};
use uuid::Uuid;

use super::Inner;
use crate::events;
use crate::row::Row;
use crate::store;

/// When each running sandbox gets new identity files. Lost with the process: a sandbox not in it gets them at once.
#[derive(Default)]
pub(super) struct Renewals(Mutex<Renewing>);

#[derive(Default)]
struct Renewing {
    /// Rises whenever rights were taken away. Files that were asked for before that say nothing about now.
    epoch: u64,
    of: HashMap<SandboxId, Renewal>,
}

struct Renewal {
    at: Timestamp,
    compute: Option<ComputeId>,
    org: Uuid,
    workspace: Uuid,
}

impl Renewals {
    /// Whether `row` needs new files: they are old, or they name another compute.
    pub(super) fn due(&self, row: &Row, now: Timestamp) -> bool {
        self.lock()
            .of
            .get(&row.key.id)
            .is_none_or(|r| r.at <= now || r.compute != row.compute)
    }

    /// To be read before the files are asked for, and given to [`put`](Self::put) with them.
    pub(super) fn epoch(&self) -> u64 {
        self.lock().epoch
    }

    /// Files asked for in `epoch` are good until `at`. Nothing is kept when rights were taken away since: the next
    /// look asks again.
    pub(super) fn put(&self, row: &Row, at: Timestamp, epoch: u64) {
        let mut renewing = self.lock();
        if renewing.epoch == epoch {
            let renewal = Renewal {
                at,
                compute: row.compute,
                org: row.key.org.as_uuid(),
                workspace: row.key.workspace.as_uuid(),
            };
            renewing.of.insert(row.key.id, renewal);
        }
    }

    /// The sandbox is over.
    pub(super) fn forget(&self, id: SandboxId) {
        self.lock().of.remove(&id);
    }

    /// Every sandbox of the workspace, or of the organization, asks again.
    fn revoke(&self, org: Uuid, workspace: Option<Uuid>) {
        let mut renewing = self.lock();
        renewing.epoch += 1;
        renewing
            .of
            .retain(|_, r| r.org != org || workspace.is_some_and(|w| w != r.workspace));
    }

    /// Every sandbox asks again.
    fn revoke_all(&self) {
        let mut renewing = self.lock();
        renewing.epoch += 1;
        renewing.of.clear();
    }

    /// How many sandboxes have files that are still good.
    pub(super) fn count(&self) -> usize {
        self.lock().of.len()
    }

    fn lock(&self) -> MutexGuard<'_, Renewing> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl fmt::Debug for Renewals {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Renewals({})", self.count())
    }
}

/// How far this manager has read the events; `None` until its first read.
#[derive(Debug, Default)]
pub(super) struct Position(Mutex<Option<i64>>);

impl Position {
    fn get(&self) -> Option<i64> {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn set(&self, position: i64) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = Some(position);
    }
}

impl Inner {
    /// Acts on the events since the last call. One call runs at a time.
    ///
    /// # Errors
    /// The database's. The position stays before what was not done, and the next call does it.
    pub(super) async fn revocations(&self) -> Result<(), StoreError> {
        loop {
            let page = match self.position.get() {
                Some(position) => events::after(&self.parts.store, position).await?,
                None => None,
            };
            let Some(page) = page else {
                // The first read, or events are gone unread: everyone asks again. The position first, so that an
                // event in between is read and not lost.
                let newest = events::newest(&self.parts.store).await?;
                self.renewals.revoke_all();
                self.position.set(newest);
                return Ok(());
            };
            for revocation in page.revocations {
                self.revoke(revocation).await?;
            }
            self.position.set(page.through);
            if !page.more {
                return Ok(());
            }
        }
    }

    async fn revoke(&self, revocation: Revocation) -> Result<(), StoreError> {
        match revocation {
            Revocation::Ended {
                org_id,
                principal_id,
            } => {
                // Also for a start under way, which asked for its files before this.
                self.renewals.revoke(org_id, None);
                let live = events::live_of_owner(&self.parts.store, org_id, principal_id).await?;
                for key in live {
                    store::stop(&self.parts.store, &key, StopReason::Admin, self.now()).await?;
                }
            }
            Revocation::Recheck {
                org_id,
                workspace_id,
            } => self.renewals.revoke(org_id, workspace_id),
        }
        Ok(())
    }
}
