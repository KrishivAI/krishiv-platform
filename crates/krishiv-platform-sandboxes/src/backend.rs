// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The backends as the manager holds them: several of different types in one list, and no call without a time limit.

use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

use krishiv_platform_sandbox_backend::{
    InstallId, Listed, Observed, Output, OutputPlace, SandboxBackend, SandboxCaps, SandboxError,
    SandboxRef, SandboxSpec,
};
use krishiv_platform_types::SandboxId;

/// The future of a backend's call.
pub type BackendFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// A [`SandboxBackend`] of any type. Every backend is one; nothing implements it by hand.
pub trait AnyBackend: Send + Sync + 'static {
    /// [`SandboxBackend::kind`].
    fn kind(&self) -> &'static str;
    /// [`SandboxBackend::capabilities`].
    fn capabilities(&self) -> BackendFuture<'_, SandboxCaps>;
    /// [`SandboxBackend::create`].
    fn create<'a>(
        &'a self,
        spec: &'a SandboxSpec,
    ) -> BackendFuture<'a, Result<SandboxRef, SandboxError>>;
    /// [`SandboxBackend::halt`].
    fn halt<'a>(&'a self, r: &'a SandboxRef) -> BackendFuture<'a, Result<(), SandboxError>>;
    /// [`SandboxBackend::destroy`].
    fn destroy<'a>(&'a self, r: &'a SandboxRef) -> BackendFuture<'a, Result<(), SandboxError>>;
    /// [`SandboxBackend::destroy_id`].
    fn destroy_id(&self, id: SandboxId) -> BackendFuture<'_, Result<(), SandboxError>>;
    /// [`SandboxBackend::observe`].
    fn observe<'a>(
        &'a self,
        r: &'a SandboxRef,
    ) -> BackendFuture<'a, Result<Observed, SandboxError>>;
    /// [`SandboxBackend::list`].
    fn list<'a>(
        &'a self,
        install: &'a InstallId,
    ) -> BackendFuture<'a, Result<Vec<Listed>, SandboxError>>;
    /// [`SandboxBackend::output`].
    fn output<'a>(
        &'a self,
        r: &'a SandboxRef,
        from: Option<&'a OutputPlace>,
    ) -> BackendFuture<'a, Result<Output, SandboxError>>;
}

impl<B: SandboxBackend + 'static> AnyBackend for B {
    fn kind(&self) -> &'static str {
        SandboxBackend::kind(self)
    }

    fn capabilities(&self) -> BackendFuture<'_, SandboxCaps> {
        Box::pin(SandboxBackend::capabilities(self))
    }

    fn create<'a>(
        &'a self,
        spec: &'a SandboxSpec,
    ) -> BackendFuture<'a, Result<SandboxRef, SandboxError>> {
        Box::pin(SandboxBackend::create(self, spec))
    }

    fn halt<'a>(&'a self, r: &'a SandboxRef) -> BackendFuture<'a, Result<(), SandboxError>> {
        Box::pin(SandboxBackend::halt(self, r))
    }

    fn destroy<'a>(&'a self, r: &'a SandboxRef) -> BackendFuture<'a, Result<(), SandboxError>> {
        Box::pin(SandboxBackend::destroy(self, r))
    }

    fn destroy_id(&self, id: SandboxId) -> BackendFuture<'_, Result<(), SandboxError>> {
        Box::pin(SandboxBackend::destroy_id(self, id))
    }

    fn observe<'a>(
        &'a self,
        r: &'a SandboxRef,
    ) -> BackendFuture<'a, Result<Observed, SandboxError>> {
        Box::pin(SandboxBackend::observe(self, r))
    }

    fn list<'a>(
        &'a self,
        install: &'a InstallId,
    ) -> BackendFuture<'a, Result<Vec<Listed>, SandboxError>> {
        Box::pin(SandboxBackend::list(self, install))
    }

    fn output<'a>(
        &'a self,
        r: &'a SandboxRef,
        from: Option<&'a OutputPlace>,
    ) -> BackendFuture<'a, Result<Output, SandboxError>> {
        Box::pin(SandboxBackend::output(self, r, from))
    }
}

impl fmt::Debug for dyn AnyBackend {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.kind())
    }
}

/// The answer of a backend's call, or `Unavailable` when it takes longer than `limit`.
///
/// # Errors
/// The call's own.
pub(crate) async fn within<T>(
    limit: Duration,
    call: BackendFuture<'_, Result<T, SandboxError>>,
) -> Result<T, SandboxError> {
    tokio::time::timeout(limit, call).await.unwrap_or_else(|_| {
        Err(SandboxError::Unavailable {
            reason: format!("no answer within {} s", limit.as_secs()),
        })
    })
}
