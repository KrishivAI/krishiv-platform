// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What an edition of the binary links in beyond the open platform: [`Extensions`], handed to [`crate::run`].
//!
//! The seams: [`Tenancy`], the workspace lifecycle (list, create, rename, delete, restore, retry), and
//! [`PluggedComputes`], where computes run. The open edition links [`Extensions::open`].

mod computes;

#[cfg(feature = "ext-suite")]
mod suite;

use std::sync::Arc;

use krishiv_platform_api::{ApiRouter, MountError, RouteEntry};
use krishiv_platform_catalog::workspace_names::WorkspaceNames;
use krishiv_platform_ext::EventSink;
use krishiv_platform_store::Store;
use krishiv_platform_store::queue::housekeeping::Work;
use krishiv_platform_tenancy::runner::{StepFailure, WorkspaceCreate};

use crate::mounts::PublicState;
use crate::serve::log;

pub(crate) use computes::Reachable;
pub use computes::{OpenComputes, PluggedComputes};
#[cfg(feature = "ext-suite")]
pub use suite::{SuiteError, tenancy_suite};

/// The extensions one binary links: [`crate::run`] threads them to the public routes and the housekeeping loop.
#[derive(Clone)]
pub struct Extensions {
    /// The workspace lifecycle.
    pub tenancy: Arc<dyn Tenancy>,
    /// Where product events go; `None`: the staging folder of a storage root, and no events without one.
    pub events: Option<Arc<dyn EventSink>>,
    /// Where computes run; `None`: where the environment says (`crate::compute_loop`). With one, those settings are
    /// refused.
    pub computes: Option<Arc<dyn PluggedComputes>>,
}

impl Extensions {
    /// The open edition's extensions.
    #[must_use]
    pub fn open() -> Self {
        Self {
            tenancy: Arc::new(LegacyTenancy),
            events: None,
            computes: None,
        }
    }
}

impl std::fmt::Debug for Extensions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Extensions").finish_non_exhaustive()
    }
}

/// The workspace lifecycle an edition serves: its public entries, their mount and the housekeeping work behind them.
pub trait Tenancy: Send + Sync {
    /// The public entries this extension serves ([`crate::serve::public_entries_with`] lists them).
    fn entries(&self) -> Vec<&'static RouteEntry>;

    /// Mounts the handlers of [`Tenancy::entries`] (and any the open platform keeps with them) on `router`.
    ///
    /// # Errors
    /// [`MountError`] when a handler's entry is unknown to the router.
    fn mount(
        &self,
        router: ApiRouter<PublicState>,
        store: &Store,
    ) -> Result<ApiRouter<PublicState>, MountError>;

    /// The housekeeping work this extension runs.
    fn work(&self, store: &Store) -> Vec<Arc<dyn Work>>;
}

/// The open platform's single workspace, made by `platformd init`: no lifecycle routes and no work of its own.
#[derive(Debug, Clone, Copy)]
pub struct OneWorkspace;

impl Tenancy for OneWorkspace {
    fn entries(&self) -> Vec<&'static RouteEntry> {
        Vec::new()
    }

    fn mount(
        &self,
        router: ApiRouter<PublicState>,
        _store: &Store,
    ) -> Result<ApiRouter<PublicState>, MountError> {
        Ok(router)
    }

    fn work(&self, _store: &Store) -> Vec<Arc<dyn Work>> {
        Vec::new()
    }
}

/// Today's behaviour, until the workspace routes move out of the open platform: the tenancy module's entries and mount
/// and the `workspace.create` runner.
#[derive(Debug, Clone, Copy)]
struct LegacyTenancy;

impl Tenancy for LegacyTenancy {
    fn entries(&self) -> Vec<&'static RouteEntry> {
        krishiv_platform_tenancy::entries()
    }

    fn mount(
        &self,
        router: ApiRouter<PublicState>,
        _store: &Store,
    ) -> Result<ApiRouter<PublicState>, MountError> {
        krishiv_platform_tenancy::mount_single(router, &(Arc::new(WorkspaceNames) as _))
    }

    fn work(&self, store: &Store) -> Vec<Arc<dyn Work>> {
        // No steps yet: an organization admin's `POST /org/workspaces` makes the workspace `active` on the runner's
        // first attempt.
        vec![Arc::new(WorkspaceCreate::new(
            store.clone(),
            Vec::new(),
            Arc::new(log_step_failure),
        ))]
    }
}

fn log_step_failure(failure: &StepFailure) {
    log(
        "workspace_create_step_failed",
        &format!(
            "operation {} workspace {} step {} support_id {}: {} ({})",
            failure.operation,
            failure.workspace_id,
            failure.step,
            failure.support_id,
            failure.error.message(),
            failure.error.cause().map_or("no cause", |c| c.as_str()),
        ),
    );
}
