// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Webhooks and feature flags.

use std::sync::Arc;

use krishiv_platform_api::{ApiRouter, RouteEntry};
use krishiv_platform_outbound::Rules;
use krishiv_platform_outbound::resolve::SystemResolver;
use krishiv_platform_store::Store;

use crate::mounts::PublicState;
use crate::serve::{ServeConfig, ServeError};
use crate::{flag_routes, webhook_routes};

/// The entries of the webhook and flag routes.
pub(in crate::serve) fn entries() -> Vec<&'static RouteEntry> {
    let mut entries = Vec::new();
    entries.extend(webhook_routes::entries());
    entries.extend(flag_routes::entries());
    entries
}

/// The webhook routes' state: `https` only, under the install's egress policy.
pub(in crate::serve) fn state(config: &ServeConfig, store: &Store) -> webhook_routes::Webhooks {
    webhook_routes::Webhooks::new(
        store.clone(),
        Rules {
            egress: config.egress.clone(),
            allow_http: false,
        },
        Arc::new(SystemResolver),
        Arc::new(webhook_routes::NoSecrets),
    )
}

/// Mounts the webhook routes (`api.md` section 8a) and the flag routes. No secrets store yet, so a webhook's create
/// answers `503`.
pub(in crate::serve) fn mount(
    router: ApiRouter<PublicState>,
) -> Result<ApiRouter<PublicState>, ServeError> {
    let router = webhook_routes::mount(router)?;
    Ok(flag_routes::mount(router)?)
}
