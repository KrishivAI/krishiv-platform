// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! A workspace's home, setup and health pages. Their entries are the frame's.

use std::sync::Arc;

use krishiv_platform_api::ApiRouter;
use krishiv_platform_api::health::{Health, mount_health};
use krishiv_platform_api::home::{Home, mount_home};
use krishiv_platform_api::onboarding::mount_onboarding;
use krishiv_platform_computes::health::ComputesHealth;
use krishiv_platform_computes::home::ComputesHome;
use krishiv_platform_records::health::QueriesHealth;
use krishiv_platform_store::Store;

use crate::mounts::PublicState;
use crate::serve::ServeError;

/// Mounts home, setup and health.
pub(in crate::serve) fn mount(
    router: ApiRouter<PublicState>,
    store: &Store,
) -> Result<ApiRouter<PublicState>, ServeError> {
    // The frame's `GET /api/v1/w/{ws}/home` (API1-6), with the compute manager's section.
    let home = Home::new(store.clone()).section(Arc::new(ComputesHome));
    let router = mount_onboarding(mount_home(router, &home)?, store)?;
    // The frame's `GET /api/v1/w/{ws}/health` (OP-1 piece 4): the compute manager's part, then records'.
    let health = Health::new(store.clone())
        .part(Arc::new(ComputesHealth))
        .part(Arc::new(QueriesHealth));
    let router = mount_health(router, &health)?;
    Ok(router)
}
