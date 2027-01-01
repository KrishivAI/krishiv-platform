// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The seal of the export's header value: the purpose `lineage.export`, bound to the workspace, the address's origin
//! and the header's name, under the organization's key. A value given for one receiver does not open for another.

use std::sync::Arc;

use krishiv_platform_secrets::file_root::FileRoot;
use krishiv_platform_secrets::{Purpose, Sealed, SecretValue, Secrets};
use krishiv_platform_types::Secret;
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::root_key::RootKeys;

/// The value cannot be sealed or opened now. It never carries the value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("the header's value cannot be sealed or opened")]
pub(crate) struct NoSeal;

/// What a value is sealed for.
#[derive(Debug, Clone, Copy)]
pub(crate) struct HeaderOf<'a> {
    pub org_id: Uuid,
    pub workspace_id: Uuid,
    /// The scheme, host and port: [`super::origin`].
    pub origin: &'a str,
    /// In lower case.
    pub name: &'a str,
}

/// Seals and opens header values; without root keys it does neither.
#[derive(Debug, Clone)]
pub(crate) struct HeaderSealer(pub(crate) Option<Arc<RootKeys>>);

impl HeaderSealer {
    async fn secrets(&self) -> Result<Arc<Secrets<FileRoot>>, NoSeal> {
        let keys = self.0.as_ref().ok_or(NoSeal)?;
        keys.secrets().await.map_err(|_| NoSeal)?.ok_or(NoSeal)
    }

    /// The bytes to store.
    pub(crate) async fn seal(&self, of: HeaderOf<'_>, value: &Secret) -> Result<Vec<u8>, NoSeal> {
        let value = SecretValue::from_zeroizing(Zeroizing::new(value.expose().as_bytes().to_vec()));
        let sealed = self
            .secrets()
            .await?
            .seal(
                of.org_id,
                Purpose::LineageExport,
                &[
                    of.workspace_id.as_bytes(),
                    of.origin.as_bytes(),
                    of.name.as_bytes(),
                ],
                &value,
            )
            .await
            .map_err(|_| NoSeal)?;
        Ok(sealed.as_bytes().to_vec())
    }

    /// The value.
    pub(crate) async fn open(
        &self,
        of: HeaderOf<'_>,
        sealed: &[u8],
    ) -> Result<Zeroizing<Vec<u8>>, NoSeal> {
        let sealed = Sealed::parse(sealed.to_vec()).map_err(|_| NoSeal)?;
        let value = self
            .secrets()
            .await?
            .open(
                of.org_id,
                Purpose::LineageExport,
                &[
                    of.workspace_id.as_bytes(),
                    of.origin.as_bytes(),
                    of.name.as_bytes(),
                ],
                &sealed,
            )
            .await
            .map_err(|_| NoSeal)?;
        Ok(Zeroizing::new(value.expose().to_vec()))
    }
}
