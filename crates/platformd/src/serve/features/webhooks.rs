// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Webhooks and feature flags.

use std::sync::Arc;

use krishiv_platform_api::{ApiRouter, RouteEntry};
use krishiv_platform_outbound::resolve::SystemResolver;
use krishiv_platform_outbound::{Client, Limits, Rules};
use krishiv_platform_store::Store;

use crate::mounts::PublicState;
use crate::root_key::RootKeys;
use crate::serve::{ServeConfig, ServeError};
use crate::webhook_routes::{MintSecrets, NoSecrets};
use crate::webhook_secrets::RootSigning;
use crate::webhook_sender::Sender;
use crate::{flag_routes, webhook_routes};

/// The entries of the webhook and flag routes.
pub(in crate::serve) fn entries() -> Vec<&'static RouteEntry> {
    let mut entries = Vec::new();
    entries.extend(webhook_routes::entries());
    entries.extend(flag_routes::entries());
    entries
}

/// Where a webhook may go: `https` only, under the install's egress policy.
fn rules(config: &ServeConfig) -> Rules {
    Rules {
        egress: config.egress.clone(),
        allow_http: false,
    }
}

/// The webhook routes' state. Without a root key a create answers `503`.
pub(in crate::serve) fn state(
    config: &ServeConfig,
    store: &Store,
    root_keys: Option<&Arc<RootKeys>>,
) -> webhook_routes::Webhooks {
    let secrets: Arc<dyn MintSecrets> = match root_keys {
        Some(keys) => Arc::new(RootSigning(Arc::clone(keys))),
        None => Arc::new(NoSecrets),
    };
    webhook_routes::Webhooks::new(
        store.clone(),
        rules(config),
        Arc::new(SystemResolver),
        secrets,
    )
}

/// The webhooks' sender; `None` without a root key, where no webhook can be made.
pub(in crate::serve) fn sender(
    config: &ServeConfig,
    store: &Store,
    root_keys: Option<&Arc<RootKeys>>,
) -> Result<Option<Sender>, ServeError> {
    let Some(keys) = root_keys else {
        return Ok(None);
    };
    let client = Client::new(rules(config), Limits::default())
        .map_err(|e| ServeError::Config(format!("the webhooks' client: {e}")))?;
    Ok(Some(Sender::new(
        store.clone(),
        client,
        Arc::new(RootSigning(Arc::clone(keys))),
    )))
}

/// Mounts the webhook routes (`api.md` section 8a) and the flag routes.
pub(in crate::serve) fn mount(
    router: ApiRouter<PublicState>,
) -> Result<ApiRouter<PublicState>, ServeError> {
    let router = webhook_routes::mount(router)?;
    Ok(flag_routes::mount(router)?)
}
