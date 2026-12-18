// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! The record of every key that is cut: what a backend that cuts keys reports, before it hands one out.

use std::error::Error;
use std::future::Future;
use std::sync::Arc;

use uuid::Uuid;

use super::KeyRequest;

/// One key handed out: a new one, or the same one again from the cutter's cache. It names the key by
/// [`KeyCut::key_id`] and holds no part of the key itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyCut {
    /// What was asked. On a hand-out from the cache, the request of that hand-out (its support id is its own).
    pub request: KeyRequest,
    /// The key's id, made at the cut and kept with the cached key.
    pub key_id: Uuid,
    /// When the key was cut, the same on each of its hand-outs.
    pub at: jiff::Timestamp,
    /// When the key stops working.
    pub expires_at: jiff::Timestamp,
    /// When this hand-out was made from the cache; `None` for the cut itself.
    pub handed_again_at: Option<jiff::Timestamp>,
}

/// Why a cut could not be recorded. It must not quote a key: the recorder is never given one.
pub type RecordError = Box<dyn Error + Send + Sync>;

/// Where a backend that cuts keys records them.
pub trait KeyRecorder: Send + Sync {
    /// Records `cut`, and returns only once the record would survive a crash: the key is handed out after this, and
    /// not at all when it fails.
    fn record(&self, cut: KeyCut) -> impl Future<Output = Result<(), RecordError>> + Send;
}

impl<R: KeyRecorder> KeyRecorder for Arc<R> {
    async fn record(&self, cut: KeyCut) -> Result<(), RecordError> {
        R::record(self, cut).await
    }
}
