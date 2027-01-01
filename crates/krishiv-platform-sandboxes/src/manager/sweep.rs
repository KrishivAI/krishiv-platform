// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The sweep: sandboxes of this install that no live row knows, and rows too old to keep.

use std::time::Duration;

use jiff::SignedDuration;
use krishiv_platform_api::sandboxes::LEASE;
use krishiv_platform_api::store_cause;
use krishiv_platform_store::StoreError;

use super::{Inner, after};
use crate::backend::{AnyBackend, within};
use crate::cause;
use crate::store;

/// How long the row of a sandbox that has ended is kept, or longer when it names results that are still there. Its usage is
/// kept on.
const KEPT: SignedDuration = SignedDuration::from_hours(30 * 24);
/// The most rows one sweep deletes.
const DELETED_AT_ONCE: i64 = 1000;
/// How long a backend may take for its list.
const LIST_LIMIT: Duration = Duration::from_secs(30);
/// How long a backend may take to destroy one sandbox.
const DESTROY_LIMIT: Duration = Duration::from_secs(20);

impl Inner {
    /// One sweep, the count of what runs, and a record of what the backends can do now. Answers how many sandboxes without a row it destroyed.
    pub(super) async fn sweep(&self) -> usize {
        let mut orphans = 0;
        for backend in &self.parts.backends {
            match self.sweep_backend(backend.as_ref()).await {
                Ok(destroyed) => orphans += destroyed,
                // Not knowing the rows is no reason to destroy anything.
                Err(error) => {
                    tracing::warn!(backend = backend.kind(), cause = %store_cause(&error), "no sweep")
                }
            }
        }
        let before = self.now().checked_sub(KEPT);
        if let Ok(before) = before
            && let Err(error) = store::delete_old(&self.parts.store, before, DELETED_AT_ONCE).await
        {
            tracing::warn!(cause = %store_cause(&error), "old sandboxes were not deleted");
        }
        self.parts
            .metrics
            .sandbox_orphans(u64::try_from(orphans).unwrap_or(u64::MAX));
        self.count_active().await;
        self.record_backends().await;
        orphans
    }

    async fn sweep_backend(&self, backend: &dyn AnyBackend) -> Result<usize, StoreError> {
        // A sandbox started after the backup has no row in the restored database, but it has one in the database that
        // `restore --undo` goes back to.
        if store::held(&self.parts.store).await? {
            return Ok(0);
        }
        // The list before the rows: a sandbox's row is always older than the sandbox.
        let listed = match within(LIST_LIMIT, backend.list(&self.parts.config.install)).await {
            Ok(listed) => listed,
            Err(error) => {
                tracing::warn!(backend = backend.kind(), cause = %cause::of_backend(&error), "a backend does not list its sandboxes");
                return Ok(0);
            }
        };
        let ids: Vec<_> = listed.iter().map(|found| found.id).collect();
        let live = store::live_of(&self.parts.store, &ids).await?;
        let now = self.now();
        let mut destroyed = 0;
        for found in listed {
            // A young one may belong to a start whose row ended a moment ago: that start has to finish first.
            if live.contains(&found.id) || after(found.created_at, LEASE) > now {
                continue;
            }
            match within(DESTROY_LIMIT, backend.destroy(&found.sandbox)).await {
                Ok(()) => {
                    destroyed += 1;
                    tracing::warn!(sandbox_id = %found.id, backend = backend.kind(), "a sandbox without a row was destroyed");
                }
                Err(error) => {
                    tracing::warn!(sandbox_id = %found.id, cause = %cause::of_backend(&error), "a sandbox without a row was not destroyed");
                }
            }
        }
        Ok(destroyed)
    }
}
