// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Results shared with named people of the workspace: a copy of the rows as the sharer saw them, readable until the
//! share ends.
//!
//! `POST /result-shares` ([`create`]) checks the request and writes the share as `copying`; [`copy`] then reads the
//! statement's pages ([`source`]) and stores them ([`files`]) in the hidden volume `__shared_results`; [`ready`]
//! opens the share in one short transaction. **Nobody can read a share before that commit.** What ends shares from
//! outside, and the order of locks, is `krishiv_platform_store::result_shares`; the sweep that removes files is
//! [`crate::volumes`]'s.
//!
//! [`read`] checks the reader, the sharer, the switch and the end again at every page, before the storage read and in
//! the transaction that records it. [`manage`] changes who a share is for and when it ends, and ends it.
//!
//! The people a share is for are not told of it yet: the store has no notices. When it has, the notice belongs in
//! the transaction of [`ready`].

mod copy;
pub(crate) mod create;
pub mod files;
mod manage;
mod people;
mod read;
mod ready;
pub mod route;
pub mod source;
mod view;
pub mod wire;

use std::sync::Arc;
use std::time::Duration;

use jiff::SignedDuration;
use krishiv_platform_store::Store;
use krishiv_platform_store::clock::Clock;
use tokio::sync::Semaphore;

use files::ShareFiles;
use source::ShareSource;

/// The most rows a share holds; `results.download_max_rows` can only lower it.
pub const MAX_ROWS: u64 = 100_000;
/// The most bytes of stored pages a share holds.
pub const MAX_BYTES: u64 = 64 * 1024 * 1024;
/// The most people one share is for.
pub const MAX_PEOPLE: usize = 20;
/// The most live shares one person has in a workspace.
pub const MAX_LIVE: i64 = 50;
/// The most bytes a workspace's live shares hold together. One being copied counts as [`MAX_BYTES`].
pub const MAX_WORKSPACE_BYTES: i64 = 5 * 1024 * 1024 * 1024;
/// How long a share lasts when the request does not say.
pub const DEFAULT_LIFE: SignedDuration = SignedDuration::from_hours(7 * 24);
/// The shortest life of a share.
pub const MIN_LIFE: SignedDuration = SignedDuration::from_hours(1);
/// The longest life of a share.
pub const MAX_LIFE: SignedDuration = SignedDuration::from_hours(30 * 24);
/// The copies one replica runs at a time; each holds one page in memory.
pub const COPIES: usize = 2;
/// How long a copy may take before it ends as failed.
pub const COPY_LIMIT: Duration = Duration::from_mins(5);

/// The service of shared results. A clone is the same service.
#[derive(Clone)]
pub struct ResultShares {
    store: Store,
    clock: Arc<dyn Clock>,
    source: Arc<dyn ShareSource>,
    files: Arc<dyn ShareFiles>,
    slots: Arc<Semaphore>,
}

impl std::fmt::Debug for ResultShares {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ResultShares").finish_non_exhaustive()
    }
}

impl ResultShares {
    /// The service over the statements of `source` and the storage of `files`.
    #[must_use]
    pub fn new(
        store: Store,
        clock: Arc<dyn Clock>,
        source: Arc<dyn ShareSource>,
        files: Arc<dyn ShareFiles>,
    ) -> Self {
        Self {
            store,
            clock,
            source,
            files,
            slots: Arc::new(Semaphore::new(COPIES)),
        }
    }
}
