// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! A compute backend that the binary links: [`PluggedComputes`].

use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use krishiv_platform_computes::backend::{
    ADMIN_ADDRESS, AnyBackend, BackendCaps, BackendError, BackendRef, ComputeBackend, InstallId,
    MemberId, MemberSpec, MemberToken, Observed, ObservedState, TrustMaterial,
};

use crate::compute_loop::ServiceProbe;
use crate::compute_specs::{MemberEngine, admin_address};
use crate::serve::log;

/// Where computes run, in place of the backends the environment selects. `serve` runs the same loop over it: the
/// admission of starts, the passes, the orphan sweep and the renewal of trust.
///
/// The backend must pass the suites of `krishiv-platform-compute-conformance`. Its kind is that of the engine's artifact
/// ([`MemberEngine::backend`]).
///
/// `serve` also calls each member's admin service itself, for its idle stop and to end sessions, so it must know where
/// that is: a member's reference has the field [`ADMIN_ADDRESS`], unless it is one that the built-in `kubernetes`
/// backend makes. A running member without a known admin address never becomes ready.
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

/// A linked backend, whose running members count only with a known admin address: without one the idle stop and the end
/// of a session would fail on a member that looks healthy.
pub(crate) struct Reachable {
    backend: AnyBackend,
    /// The reason was logged; every pass of every member would repeat it.
    logged: AtomicBool,
}

impl Reachable {
    pub(crate) fn new(backend: AnyBackend) -> Self {
        Self {
            backend,
            logged: AtomicBool::new(false),
        }
    }
}

impl ComputeBackend for Reachable {
    fn kind(&self) -> &'static str {
        self.backend.kind()
    }

    fn capabilities(&self) -> BackendCaps {
        self.backend.capabilities()
    }

    async fn validate(&self, spec: &MemberSpec) -> Result<(), BackendError> {
        self.backend.validate(spec).await
    }

    async fn create(&self, spec: &MemberSpec) -> Result<BackendRef, BackendError> {
        self.backend.create(spec).await
    }

    async fn start(&self, r: &BackendRef) -> Result<(), BackendError> {
        self.backend.start(r).await
    }

    async fn signal_stop(&self, r: &BackendRef) -> Result<(), BackendError> {
        self.backend.signal_stop(r).await
    }

    async fn stop(&self, r: &BackendRef, grace: Duration) -> Result<(), BackendError> {
        self.backend.stop(r, grace).await
    }

    async fn delete(&self, r: &BackendRef) -> Result<(), BackendError> {
        self.backend.delete(r).await
    }

    async fn delete_member(&self, m: &MemberId) -> Result<(), BackendError> {
        self.backend.delete_member(m).await
    }

    async fn observe(&self, r: &BackendRef) -> Result<Observed, BackendError> {
        let mut seen = self.backend.observe(r).await?;
        if seen.state == ObservedState::Running
            && let Err(e) = admin_address(seen.address.as_deref(), Some(r))
        {
            if !self.logged.swap(true, Ordering::Relaxed) {
                log(
                    "compute_admin_address_unknown",
                    &format!(
                        "a running member of the linked compute backend does not count as running: {e}; its reference \
                         needs the field {ADMIN_ADDRESS}"
                    ),
                );
            }
            // Alive, so that it can still be drained and stopped; the start timeout ends its start.
            seen.state = ObservedState::Starting;
        }
        Ok(seen)
    }

    async fn list(&self, owner: &InstallId) -> Result<Vec<(MemberId, BackendRef)>, BackendError> {
        self.backend.list(owner).await
    }

    async fn update_trust(&self, r: &BackendRef, t: &TrustMaterial) -> Result<(), BackendError> {
        self.backend.update_trust(r, t).await
    }

    async fn renew_token(&self, r: &BackendRef, token: &MemberToken) -> Result<(), BackendError> {
        self.backend.renew_token(r, token).await
    }
}

#[cfg(test)]
mod tests {
    use krishiv_platform_computes::backend::ClientEndpoints;
    use serde_json::json;

    use super::*;

    /// Sees every member in one state, with an address.
    struct Sees(ObservedState);

    impl ComputeBackend for Sees {
        fn kind(&self) -> &'static str {
            "other"
        }

        fn capabilities(&self) -> BackendCaps {
            BackendCaps::default()
        }

        async fn validate(&self, _: &MemberSpec) -> Result<(), BackendError> {
            Ok(())
        }

        async fn create(&self, _: &MemberSpec) -> Result<BackendRef, BackendError> {
            Ok(reference(json!({})))
        }

        async fn start(&self, _: &BackendRef) -> Result<(), BackendError> {
            Ok(())
        }

        async fn signal_stop(&self, _: &BackendRef) -> Result<(), BackendError> {
            Ok(())
        }

        async fn stop(&self, _: &BackendRef, _: Duration) -> Result<(), BackendError> {
            Ok(())
        }

        async fn delete(&self, _: &BackendRef) -> Result<(), BackendError> {
            Ok(())
        }

        async fn delete_member(&self, _: &MemberId) -> Result<(), BackendError> {
            Ok(())
        }

        async fn observe(&self, _: &BackendRef) -> Result<Observed, BackendError> {
            Ok(Observed {
                state: self.0,
                address: Some("member.example:15002".to_owned()),
                client_endpoints: ClientEndpoints::default(),
                ready_at: None,
                finished_at: None,
                reported_member: None,
                writer_lost: None,
                last_output: None,
            })
        }

        async fn list(&self, _: &InstallId) -> Result<Vec<(MemberId, BackendRef)>, BackendError> {
            Ok(Vec::new())
        }

        async fn update_trust(
            &self,
            _: &BackendRef,
            _: &TrustMaterial,
        ) -> Result<(), BackendError> {
            Ok(())
        }

        async fn renew_token(&self, _: &BackendRef, _: &MemberToken) -> Result<(), BackendError> {
            Ok(())
        }
    }

    fn reference(fields: serde_json::Value) -> BackendRef {
        BackendRef::from_object(fields.as_object().cloned().unwrap_or_default())
    }

    #[tokio::test]
    async fn a_member_without_a_known_admin_address_is_not_ready() -> Result<(), BackendError> {
        let exited = ObservedState::Exited { code: Some(0) };
        for (fields, sees, want) in [
            (
                json!({"admin_address": "admin.example:9000"}),
                ObservedState::Running,
                ObservedState::Running,
            ),
            // The built-in backend's reference: its admin port is known.
            (
                json!({"backend": "kubernetes"}),
                ObservedState::Running,
                ObservedState::Running,
            ),
            (json!({}), ObservedState::Running, ObservedState::Starting),
            (
                json!({"admin_address": "admin.example"}),
                ObservedState::Running,
                ObservedState::Starting,
            ),
            // What is over stays over.
            (json!({}), exited, exited),
            (json!({}), ObservedState::Absent, ObservedState::Absent),
        ] {
            let backend = Reachable::new(AnyBackend::new(Sees(sees)));
            let seen = backend.observe(&reference(fields.clone())).await?;
            assert_eq!(seen.state, want, "{fields}");
            assert_eq!(seen.address.as_deref(), Some("member.example:15002"));
        }
        Ok(())
    }
}
