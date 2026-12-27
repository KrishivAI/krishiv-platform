// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Krishiv Data Platform cost module: the cost tag keys an organization declares ([`tags`]), a workspace's budgets
//! ([`budgets`]), what a budget's day sums say ([`evaluate`]), and the job that asks it for every budget and sends the
//! events ([`watch`]).

use krishiv_platform_api::{ApiRouter, MountError, RouteEntry};

pub mod budgets;
pub mod evaluate;
mod record;
mod stop;
pub mod tags;
pub mod watch;

/// The module's entries.
#[must_use]
pub fn entries() -> Vec<&'static RouteEntry> {
    let mut entries = tags::entries();
    entries.extend(budgets::entries());
    entries
}

/// Mounts [`entries`] on `router`, answered by `budgets` and its store.
///
/// # Errors
/// [`MountError`] when an entry is not in the router's table or is mounted already.
pub fn mount<S>(
    router: ApiRouter<S>,
    budgets: &budgets::Budgets,
) -> Result<ApiRouter<S>, MountError>
where
    S: Clone + Send + Sync + 'static,
{
    budgets::mount(tags::mount(router, budgets.store())?, budgets)
}
