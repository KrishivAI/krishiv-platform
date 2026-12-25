// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What the pipeline routes ask of the installation: the folder a workspace's own pipelines keep their state in.

use std::sync::Arc;

use krishiv_platform_access::decide::RoleCheck;
use krishiv_platform_api::Caller;
use krishiv_platform_pipelines::Pipelines;
use krishiv_platform_pipelines::seams::{SeamFuture, Storage};
use krishiv_platform_pipelines::storage::StorageUri;
use krishiv_platform_store::{Store, TenantTx};
use krishiv_platform_types::log::Cause;
use krishiv_platform_types::{ApiError, ErrorCode};
use uuid::Uuid;

use crate::managed::StorageRoot;

/// The pipeline routes' state over this process's modules.
pub(crate) fn pipelines(store: &Store, root: Option<&StorageRoot>) -> Pipelines {
    Pipelines::new(
        store.clone(),
        Arc::new(RoleCheck::new(store.clone())),
        Arc::new(ManagedFolders(root.map(|root| root.url().to_owned()))),
    )
}

/// The installation's managed storage, by the address of its root; it ends in `/`.
struct ManagedFolders(Option<String>);

impl Storage for ManagedFolders {
    fn managed(&self, org: Uuid, workspace: Uuid) -> Result<Option<StorageUri>, ApiError> {
        self.0
            .as_ref()
            .map(|root| StorageUri::parse(&format!("{root}o/{org}/w/{workspace}/_pipelines")))
            .transpose()
            .map_err(|problem| {
                ApiError::new(ErrorCode::Internal, "Something went wrong on our side.")
                    .with_cause(Cause::new("the managed storage root ").cause(&problem.0.into()))
            })
    }

    /// Nobody may: the installation has no external locations yet.
    fn may_keep<'a>(
        &'a self,
        _tx: &'a mut TenantTx,
        _caller: &'a Caller,
        _workspace: Uuid,
        _folder: &'a StorageUri,
    ) -> SeamFuture<'a, bool> {
        Box::pin(async { Ok(false) })
    }
}
