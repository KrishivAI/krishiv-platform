// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! A share's files: `shares/<share id>/page-<n>.json` in the hidden volume `__shared_results`, each written once.

use std::sync::Arc;

use krishiv_platform_ext::storage::{
    AccessMode, Caller, KeyRequest, Prefix, StorageBackend, StorageError,
};
use krishiv_platform_types::{PersonId, PlatformId, ResultShareId, VolumeId, WorkspaceId};
use uuid::Uuid;

use crate::table_loads::runner::Answer;

/// The version of the stored pages: the JSON of the result route's page.
pub const FORMAT_VERSION: i32 = 1;

/// The largest stored page a read takes: a page is at most the result route's, far under this.
const MAX_PAGE: u64 = super::MAX_BYTES;

/// Which share's folder, and who acts on it.
#[derive(Debug, Clone)]
pub struct ShareFolder {
    /// The organization.
    pub org_id: Uuid,
    /// The workspace.
    pub workspace_id: Uuid,
    /// The hidden volume.
    pub volume_id: Uuid,
    /// The volume's folder, ending in `/`.
    pub location: String,
    /// The share.
    pub share_id: Uuid,
    /// The person who writes or reads.
    pub principal: Uuid,
    /// The support id of the request the work belongs to.
    pub support_id: String,
}

impl ShareFolder {
    /// The share's folder.
    fn prefix(&self) -> Result<Prefix, StorageError> {
        Prefix::folder(&format!(
            "{}shares/{}/",
            self.location,
            ResultShareId::from_uuid(self.share_id)
        ))
    }

    fn page(&self, page: u32) -> Result<Prefix, StorageError> {
        Prefix::key(&format!("{}page-{page}.json", self.prefix()?.as_str()))
    }

    fn request(&self, mode: AccessMode) -> Result<KeyRequest, StorageError> {
        Ok(KeyRequest {
            org_id: self.org_id.to_string(),
            workspace_id: WorkspaceId::from_uuid(self.workspace_id).to_string(),
            principal_id: PersonId::from_uuid(self.principal).to_string(),
            object_id: VolumeId::from_uuid(self.volume_id).to_string(),
            prefix: self.prefix()?,
            mode,
            caller: Caller::ResultShare,
            member_id: None,
            support_id: self.support_id.clone(),
        })
    }
}

/// The storage of shares' pages.
pub trait ShareFiles: Send + Sync + 'static {
    /// Writes page `page`, from 1. It is never written over.
    fn write<'a>(
        &'a self,
        folder: &'a ShareFolder,
        page: u32,
        body: Vec<u8>,
    ) -> Answer<'a, Result<(), StorageError>>;

    /// Reads page `page`, from 1.
    fn read<'a>(
        &'a self,
        folder: &'a ShareFolder,
        page: u32,
    ) -> Answer<'a, Result<Vec<u8>, StorageError>>;
}

/// [`ShareFiles`] over the installation's storage.
#[derive(Debug)]
pub struct BackendFiles<B>(Arc<B>);

impl<B> BackendFiles<B> {
    /// The files in `backend`.
    #[must_use]
    pub fn new(backend: Arc<B>) -> Self {
        Self(backend)
    }
}

impl<B: StorageBackend + 'static> ShareFiles for BackendFiles<B> {
    fn write<'a>(
        &'a self,
        folder: &'a ShareFolder,
        page: u32,
        body: Vec<u8>,
    ) -> Answer<'a, Result<(), StorageError>> {
        Box::pin(async move {
            let request = folder.request(AccessMode::ShareWrite)?;
            self.0.put_new(&request, &folder.page(page)?, body).await
        })
    }

    fn read<'a>(
        &'a self,
        folder: &'a ShareFolder,
        page: u32,
    ) -> Answer<'a, Result<Vec<u8>, StorageError>> {
        Box::pin(async move {
            let request = folder.request(AccessMode::ShareRead)?;
            self.0
                .read_share(&request, &folder.page(page)?, MAX_PAGE)
                .await
        })
    }
}
