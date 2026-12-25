// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What the manager counts. Each number is recorded after the row says it, so a lost fence counts nothing.

use std::time::Duration;

use krishiv_platform_api::store_cause;

use super::Inner;
use crate::row::{self, Row};
use crate::store;

impl Inner {
    /// Counts a sandbox that became ready: the time since it was asked for.
    pub(super) fn count_start(&self, row: &Row) {
        // The clock can have gone back between two processes; that start took no time then.
        let took =
            Duration::try_from(self.now().duration_since(row.created_at)).unwrap_or_default();
        self.parts
            .metrics
            .sandbox_started(row::profile_word(row.profile), "cold", took);
    }

    /// Counts a sandbox that is gone, with why.
    pub(super) fn count_stop(&self, row: &Row) {
        let reason = match row.stop {
            Some(reason) => row::stop_word(reason),
            None if row.problem.is_some() => "failed",
            None => "ended",
        };
        self.parts.metrics.sandbox_stopped(reason);
    }

    /// Counts the sandboxes there are. A count that fails leaves the last one.
    pub(super) async fn count_active(&self) {
        let active = match store::active(&self.parts.store).await {
            Ok(active) => active,
            Err(error) => {
                tracing::warn!(cause = %store_cause(&error), "the sandboxes were not counted");
                return;
            }
        };
        let counted: Vec<_> = active
            .into_iter()
            .map(|(profile, backend, count)| {
                let kind = self
                    .parts
                    .backends
                    .iter()
                    .map(|b| b.kind())
                    .find(|kind| *kind == backend)
                    // A backend the install no longer sets up, with rows still on it.
                    .unwrap_or("other");
                (row::profile_word(profile), kind, count)
            })
            .collect();
        self.parts.metrics.sandboxes_active(&counted);
    }
}
