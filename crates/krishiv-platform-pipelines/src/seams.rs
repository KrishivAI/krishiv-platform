// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What this module asks of storage. `platformd` implements the trait, so this crate depends on no other module.

use std::future::Future;
use std::pin::Pin;

use krishiv_platform_api::Caller;
use krishiv_platform_store::TenantTx;
use krishiv_platform_types::ApiError;
use uuid::Uuid;

use crate::storage::StorageUri;

/// The answer of a seam.
pub type SeamFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, ApiError>> + Send + 'a>>;

/// The storage pipelines keep their state in.
pub trait Storage: Send + Sync + 'static {
    /// The folder of a workspace's own pipelines, or `None` where the installation has no managed storage. A pipeline
    /// made without a `storage` gets the folder of its id in it.
    ///
    /// # Errors
    /// An internal error when the configured root is not a folder this crate can read.
    fn managed(&self, org: Uuid, workspace: Uuid) -> Result<Option<StorageUri>, ApiError>;

    /// Whether `caller` may keep a pipeline at `folder`, which they named themselves: it lies in an external location
    /// on which they hold `WRITE FILES`, and shares nothing with managed storage.
    fn may_keep<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        caller: &'a Caller,
        workspace: Uuid,
        folder: &'a StorageUri,
    ) -> SeamFuture<'a, bool>;
}
