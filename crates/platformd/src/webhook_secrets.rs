// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The webhooks' signing secrets over the install's secrets store: the value is made here, sealed under the
//! organization's key and kept in the endpoint's own row. The sealed bytes are bound to the organization, the
//! workspace, the endpoint and the generation, so bytes moved to another row, or an older secret put back as the
//! current one, do not open.

use std::sync::Arc;

use krishiv_platform_catalog::api::browse::secrets::VaultError;
use krishiv_platform_secrets::webhook::generate_signing_secret;
use krishiv_platform_secrets::{Purpose, Sealed};
use krishiv_platform_store::webhooks::Endpoint;
use krishiv_platform_types::Secret;
use krishiv_platform_types::log::Cause;
use uuid::Uuid;

use crate::log_text::log_error;
use crate::root_key::RootKeys;
use crate::secret_vault::failed;
use crate::webhook_routes::{MintFuture, MintSecrets, Minted};
use crate::webhook_sender::{OpenFuture, SecretsUnavailable, SigningSecrets};

/// The generation of a new endpoint's secret; each rotation adds one.
const FIRST: i64 = 1;

/// [`MintSecrets`] and [`SigningSecrets`] over the root keys, which are read at the first use.
#[derive(Debug, Clone)]
pub struct RootSigning(pub Arc<RootKeys>);

impl MintSecrets for RootSigning {
    fn mint(&self, org_id: Uuid, workspace_id: Uuid, id: Uuid) -> MintFuture<'_> {
        Box::pin(async move {
            let secrets = self
                .0
                .secrets()
                .await
                .map_err(|_| VaultError::Unavailable(Cause::new("the root key was not read")))?
                .ok_or(VaultError::NotSet)?;
            let value = generate_signing_secret().map_err(failed)?;
            let shown = std::str::from_utf8(value.expose())
                .map(Secret::new)
                .map_err(|_| VaultError::Failed(Cause::new("a signing secret is not text")))?;
            let sealed = secrets
                .seal(
                    org_id,
                    Purpose::WebhookSigning,
                    &[workspace_id.as_bytes(), id.as_bytes(), &FIRST.to_be_bytes()],
                    &value,
                )
                .await
                .map_err(failed)?;
            Ok(Minted {
                org_key_version: sealed.org_key_version(),
                sealed: sealed.as_bytes().to_vec(),
                generation: FIRST,
                shown,
            })
        })
    }
}

impl RootSigning {
    async fn open_one(
        &self,
        endpoint: &Endpoint,
        sealed: &[u8],
        generation: i64,
    ) -> Result<Secret, SecretsUnavailable> {
        let secrets = self
            .0
            .secrets()
            .await
            .map_err(|e| SecretsUnavailable(e.to_string()))?
            .ok_or_else(|| SecretsUnavailable("the install has no root key".to_owned()))?;
        let sealed =
            Sealed::parse(sealed.to_vec()).map_err(|e| SecretsUnavailable(e.to_string()))?;
        let value = secrets
            .open(
                endpoint.org_id,
                Purpose::WebhookSigning,
                &[
                    endpoint.workspace_id.as_bytes(),
                    endpoint.id.as_bytes(),
                    &generation.to_be_bytes(),
                ],
                &sealed,
            )
            .await
            .map_err(|e| SecretsUnavailable(e.to_string()))?;
        std::str::from_utf8(value.expose())
            .map(Secret::new)
            .map_err(|_| SecretsUnavailable("it is not text".to_owned()))
    }
}

impl SigningSecrets for RootSigning {
    /// A previous secret that does not open is logged and left out: the receiver may have the current one already.
    fn open<'a>(&'a self, endpoint: &'a Endpoint) -> OpenFuture<'a> {
        Box::pin(async move {
            let (Some(sealed), Some(generation)) =
                (&endpoint.signing_sealed, endpoint.signing_generation)
            else {
                return Err(SecretsUnavailable("the endpoint has none".to_owned()));
            };
            let mut opened = vec![self.open_one(endpoint, sealed, generation).await?];
            if let (Some(sealed), Some(generation)) =
                (&endpoint.previous_sealed, endpoint.previous_generation)
            {
                match self.open_one(endpoint, sealed, generation).await {
                    Ok(previous) => opened.push(previous),
                    Err(e) => log_error("webhook_previous_secret_unavailable", None, &e),
                }
            }
            Ok(opened)
        })
    }
}
