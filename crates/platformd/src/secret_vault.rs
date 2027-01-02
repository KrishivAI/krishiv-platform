// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The values of the workspaces' secrets ([`SecretVault`]) in the install's secrets store, under the organization's
//! key.

use std::sync::Arc;

use krishiv_platform_catalog::api::browse::secrets::{SecretOf, SecretVault, VaultError, VaultKey};
use krishiv_platform_catalog::api::secrets::{Binding as Asked, SecretKind};
use krishiv_platform_catalog::trash::BoxFuture;
use krishiv_platform_secrets::{
    ActiveKey, Binding, SecretError, SecretId, SecretValue, insert_secret, rotate_secret,
};
use krishiv_platform_store::TenantTx;
use krishiv_platform_types::Secret;
use krishiv_platform_types::log::Cause;
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::root_key::RootKeys;

/// [`SecretVault`] over the root keys, which are read at the first use.
#[derive(Debug)]
pub struct RootVault(pub Arc<RootKeys>);

impl SecretVault for RootVault {
    fn ready(&self, organization: Uuid) -> BoxFuture<'_, Result<Box<dyn VaultKey>, VaultError>> {
        Box::pin(async move {
            let secrets = self
                .0
                .secrets()
                .await
                .map_err(|_| VaultError::Unavailable(Cause::new("the root key was not read")))?
                .ok_or(VaultError::NotSet)?;
            let key = secrets.ensure_active(organization).await.map_err(failed)?;
            Ok(Box::new(Key(key)) as Box<dyn VaultKey>)
        })
    }
}

/// An organization's active key.
struct Key(ActiveKey);

impl VaultKey for Key {
    fn insert<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        of: SecretOf,
        binding: &'a Asked,
        value: &'a Secret,
    ) -> BoxFuture<'a, Result<bool, VaultError>> {
        Box::pin(async move {
            insert_secret(tx, &self.0, id(of), &bound(binding)?, &plain(value))
                .await
                .map_err(failed)
        })
    }

    fn rotate<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        of: SecretOf,
        binding: &'a Asked,
        value: &'a Secret,
    ) -> BoxFuture<'a, Result<bool, VaultError>> {
        Box::pin(async move {
            rotate_secret(tx, &self.0, id(of), &bound(binding)?, &plain(value))
                .await
                .map(|version| version.is_some())
                .map_err(failed)
        })
    }
}

const fn id(of: SecretOf) -> SecretId {
    SecretId {
        workspace: of.workspace,
        secret: of.secret,
        by: of.by,
    }
}

/// The value in memory that is wiped when it is dropped.
fn plain(value: &Secret) -> SecretValue {
    SecretValue::from_zeroizing(Zeroizing::new(value.expose().as_bytes().to_vec()))
}

fn bound(asked: &Asked) -> Result<Binding, VaultError> {
    match (asked.kind, &asked.host) {
        (SecretKind::Generic, None) => Ok(Binding::Generic),
        (SecretKind::GitCredential, Some(host)) => {
            Ok(Binding::GitCredential { host: host.clone() })
        }
        _ => Err(VaultError::Failed(Cause::new(
            "a secret's host does not go with its kind",
        ))),
    }
}

pub(crate) fn failed(error: SecretError) -> VaultError {
    match error {
        SecretError::KeyUnavailable(_) => {
            VaultError::Unavailable(Cause::new("the organization's root key is unavailable"))
        }
        SecretError::KeyRefused(_) => VaultError::Refused,
        SecretError::Store(e) => VaultError::Store(e),
        SecretError::KeyContention(_) => VaultError::Failed(Cause::new(
            "the organization's key changed too often during one write",
        )),
        SecretError::Unreadable { .. } => {
            VaultError::Failed(Cause::new("the organization's key did not open"))
        }
        _ => VaultError::Failed(Cause::new("the secrets store did not take a value")),
    }
}
