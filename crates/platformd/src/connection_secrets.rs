// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The values of the connections' secrets ([`ConnectionSecrets`]) over the install's secrets store.

use std::sync::Arc;

use krishiv_platform_catalog::connections::external::{ConnectionSecrets, NoValue, ValueFuture};
use krishiv_platform_secrets::{Binding, SecretError};
use krishiv_platform_types::log::Cause;
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::root_key::RootKeys;

/// [`ConnectionSecrets`] over the root keys, which are read at the first use; `None` without a secrets store.
#[derive(Debug)]
pub struct RootConnectionSecrets(Option<Arc<RootKeys>>);

impl RootConnectionSecrets {
    /// The values under `keys`.
    #[must_use]
    pub fn new(keys: Option<Arc<RootKeys>>) -> Self {
        Self(keys)
    }
}

impl ConnectionSecrets for RootConnectionSecrets {
    fn open(
        &self,
        org_id: Uuid,
        workspace_id: Uuid,
        secret: Uuid,
        version: i64,
    ) -> ValueFuture<'_> {
        Box::pin(async move {
            let none = || unavailable("the install has no root key");
            let keys = self.0.as_ref().ok_or_else(none)?;
            let secrets = keys
                .secrets()
                .await
                .map_err(|_| unavailable("the install's root key cannot be used"))?
                .ok_or_else(none)?;
            let value = secrets
                .resolve_version(org_id, workspace_id, secret, version, &Binding::Generic)
                .await
                .map_err(|error| match error {
                    SecretError::NotFound(_) => NoValue::Gone,
                    SecretError::KindMismatch(_) => unavailable("the secret is of another kind"),
                    SecretError::Unreadable { .. } => unavailable("the secret did not open"),
                    SecretError::KeyRefused(_) => unavailable("the root key refused"),
                    SecretError::KeyUnavailable(_) => unavailable("the root key did not answer"),
                    _ => unavailable("the secrets store failed"),
                })?;
            Ok(Zeroizing::new(value.expose().to_vec()))
        })
    }
}

fn unavailable(why: &'static str) -> NoValue {
    NoValue::Unavailable(Cause::new(why))
}
