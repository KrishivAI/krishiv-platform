// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The values of the connections' secrets over the install's secrets store: read for a test ([`ConnectionSecrets`]) and
//! stored for a rotation ([`RotatedSecrets`]).

use std::sync::Arc;

use krishiv_platform_catalog::connections::external::{ConnectionSecrets, NoValue, ValueFuture};
use krishiv_platform_catalog::connections::rotation::{
    NewValue, RotatedSecrets, SealFuture, SealingKey,
};
use krishiv_platform_catalog::connections::tasks::SECRET_UNAVAILABLE;
use krishiv_platform_secrets::{
    ActiveKey, Binding, SecretError, SecretId, SecretValue, insert_waiting_version,
};
use krishiv_platform_store::TenantTx;
use krishiv_platform_types::log::Cause;
use krishiv_platform_types::{ApiError, ErrorCode};
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::root_key::RootKeys;

/// [`ConnectionSecrets`] and [`RotatedSecrets`] over the root keys, which are read at the first use; `None` without a secrets store.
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

impl RotatedSecrets for RootConnectionSecrets {
    fn key(&self, org_id: Uuid) -> SealFuture<'_, Box<dyn SealingKey>> {
        Box::pin(async move {
            let none = || no_store("the install has no root key");
            let keys = self.0.as_ref().ok_or_else(none)?;
            let secrets = keys
                .secrets()
                .await
                .map_err(|_| no_store("the install's root key cannot be used"))?
                .ok_or_else(none)?;
            let key = secrets.ensure_active(org_id).await.map_err(not_stored)?;
            Ok(Box::new(OrgKey(key)) as Box<dyn SealingKey>)
        })
    }
}

/// The organization's key, as it was when a rotation began.
struct OrgKey(ActiveKey);

impl SealingKey for OrgKey {
    fn store<'a>(&'a self, tx: &'a mut TenantTx, new: NewValue<'a>) -> SealFuture<'a, Option<i64>> {
        Box::pin(async move {
            let id = SecretId {
                workspace: new.workspace_id,
                secret: new.secret,
                by: new.by,
            };
            let bytes = Zeroizing::new(new.value.expose().as_bytes().to_vec());
            let value = SecretValue::from_zeroizing(bytes);
            insert_waiting_version(tx, &self.0, id, &Binding::Generic, &value)
                .await
                .map_err(not_stored)
        })
    }
}

/// Why a value could not be stored. The caller gets no more than that it was not.
fn not_stored(error: SecretError) -> ApiError {
    match error {
        SecretError::NotFound(_) => ApiError::new(
            ErrorCode::Conflict,
            "The connection's secret is gone. Give the connection another one.",
        ),
        SecretError::KeyRefused(_) => no_store("the root key refused"),
        SecretError::KeyUnavailable(_) => no_store("the root key did not answer"),
        SecretError::Unreadable { .. } => no_store("the organization's key did not open"),
        _ => no_store("the secrets store failed"),
    }
}

fn no_store(why: &'static str) -> ApiError {
    ApiError::new(
        ErrorCode::Unavailable,
        "The new password cannot be stored now. Ask the platform's administrator to look at `platformd`'s log.",
    )
    .with_class(SECRET_UNAVAILABLE, None)
    .with_cause(Cause::new(why))
}

fn unavailable(why: &'static str) -> NoValue {
    NoValue::Unavailable(Cause::new(why))
}
