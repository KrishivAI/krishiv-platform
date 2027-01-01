// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Webhooks, the lineage export and feature flags.

use std::sync::Arc;

use krishiv_platform_api::{ApiRouter, RouteEntry};
use krishiv_platform_outbound::resolve::SystemResolver;
use krishiv_platform_outbound::{OutboundError, Rules};
use krishiv_platform_store::Store;

use crate::lineage_export::routes::{self as lineage_export, LineageExports};
use crate::lineage_export::sealer::HeaderSealer;
use crate::lineage_export::sender::{LineageSender, Poster};
use crate::mounts::PublicState;
use crate::root_key::RootKeys;
use crate::serve::{ServeConfig, ServeError};
use crate::{flag_routes, webhook_routes};

/// The entries of the webhook and flag routes.
pub(in crate::serve) fn entries() -> Vec<&'static RouteEntry> {
    let mut entries = Vec::new();
    entries.extend(webhook_routes::entries());
    entries.extend(lineage_export::entries());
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

/// The lineage export: its routes' state, which checks an address as `webhooks` does, and its loop.
pub(in crate::serve) fn lineage(
    config: &ServeConfig,
    store: &Store,
    webhooks: &webhook_routes::Webhooks,
    root_keys: Option<&Arc<RootKeys>>,
) -> Result<(LineageExports, LineageSender), ServeError> {
    let poster = Poster::new(&config.egress).map_err(|e: OutboundError| {
        ServeError::Config(format!("the lineage export's HTTP client: {e}"))
    })?;
    let sealer = HeaderSealer(root_keys.cloned());
    let routes = LineageExports::new(
        store.clone(),
        webhooks.clone(),
        sealer.clone(),
        poster.clone(),
    );
    let sender = LineageSender::new(store.clone(), poster, sealer, &config.console_url);
    Ok((routes, sender))
}

/// Mounts the webhook routes (`api.md` section 8a), the lineage export's and the flag routes. No secrets store yet, so a webhook's create
/// answers `503`.
pub(in crate::serve) fn mount(
    router: ApiRouter<PublicState>,
) -> Result<ApiRouter<PublicState>, ServeError> {
    let router = webhook_routes::mount(router)?;
    let router = lineage_export::mount(router)?;
    Ok(flag_routes::mount(router)?)
}
