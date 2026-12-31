// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! A compute backend that the binary links: [`PluggedComputes`].

use std::future::Future;
use std::pin::Pin;

use krishiv_platform_computes::backend::{AnyBackend, InstallId};

use crate::compute_loop::ServiceProbe;
use crate::compute_specs::MemberEngine;

/// Where computes run, in place of the backends the environment selects. `serve` runs the same loop over it: the
/// admission of starts, the passes, the orphan sweep and the renewal of trust.
///
/// The backend must pass the suites of `krishiv-platform-compute-conformance`. Its kind is that of the engine's artifact
/// ([`MemberEngine::backend`]).
pub trait PluggedComputes: Send + Sync {
    /// The engine members run. Asked once, before the backend is opened.
    fn engine(&self) -> MemberEngine;

    /// Opens the backend. `serve` asks once the install exists, off the start of its listeners.
    ///
    /// # Errors
    /// Why it cannot be opened now, without a secret: it is logged, and `serve` asks again.
    fn open(
        &self,
        with: OpenComputes,
    ) -> Pin<Box<dyn Future<Output = Result<AnyBackend, String>> + Send + '_>>;
}

/// What `serve` gives a backend it opens.
#[derive(Debug)]
#[non_exhaustive]
pub struct OpenComputes {
    /// The install whose members it holds.
    pub install: InstallId,
    /// Checks a member ready at its admin address, with the install's trust.
    pub probe: ServiceProbe,
    /// The base URL of the compute-internal listener as this machine reaches it; `None` without one.
    pub compute_internal: Option<String>,
}
