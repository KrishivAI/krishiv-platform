// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! A backend whose type is not known where it is used: [`AnyBackend`] holds any [`ComputeBackend`] and is one itself.

use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use crate::{
    BackendCaps, BackendError, BackendRef, ComputeBackend, InstallId, MemberId, MemberSpec,
    MemberToken, Observed, TrustMaterial,
};

type Answer<'a, T> = Pin<Box<dyn Future<Output = Result<T, BackendError>> + Send + 'a>>;

/// [`ComputeBackend`] with boxed futures, so that it can be a trait object. Every backend has it.
trait Dyn: Send + Sync {
    fn kind(&self) -> &'static str;
    fn capabilities(&self) -> BackendCaps;
    fn validate<'a>(&'a self, spec: &'a MemberSpec) -> Answer<'a, ()>;
    fn create<'a>(&'a self, spec: &'a MemberSpec) -> Answer<'a, BackendRef>;
    fn start<'a>(&'a self, r: &'a BackendRef) -> Answer<'a, ()>;
    fn signal_stop<'a>(&'a self, r: &'a BackendRef) -> Answer<'a, ()>;
    fn stop<'a>(&'a self, r: &'a BackendRef, grace: Duration) -> Answer<'a, ()>;
    fn delete<'a>(&'a self, r: &'a BackendRef) -> Answer<'a, ()>;
    fn delete_member<'a>(&'a self, m: &'a MemberId) -> Answer<'a, ()>;
    fn observe<'a>(&'a self, r: &'a BackendRef) -> Answer<'a, Observed>;
    fn list<'a>(&'a self, owner: &'a InstallId) -> Answer<'a, Vec<(MemberId, BackendRef)>>;
    fn update_trust<'a>(&'a self, r: &'a BackendRef, t: &'a TrustMaterial) -> Answer<'a, ()>;
    fn renew_token<'a>(&'a self, r: &'a BackendRef, token: &'a MemberToken) -> Answer<'a, ()>;
}

impl<B: ComputeBackend> Dyn for B {
    fn kind(&self) -> &'static str {
        ComputeBackend::kind(self)
    }

    fn capabilities(&self) -> BackendCaps {
        ComputeBackend::capabilities(self)
    }

    fn validate<'a>(&'a self, spec: &'a MemberSpec) -> Answer<'a, ()> {
        Box::pin(ComputeBackend::validate(self, spec))
    }

    fn create<'a>(&'a self, spec: &'a MemberSpec) -> Answer<'a, BackendRef> {
        Box::pin(ComputeBackend::create(self, spec))
    }

    fn start<'a>(&'a self, r: &'a BackendRef) -> Answer<'a, ()> {
        Box::pin(ComputeBackend::start(self, r))
    }

    fn signal_stop<'a>(&'a self, r: &'a BackendRef) -> Answer<'a, ()> {
        Box::pin(ComputeBackend::signal_stop(self, r))
    }

    fn stop<'a>(&'a self, r: &'a BackendRef, grace: Duration) -> Answer<'a, ()> {
        Box::pin(ComputeBackend::stop(self, r, grace))
    }

    fn delete<'a>(&'a self, r: &'a BackendRef) -> Answer<'a, ()> {
        Box::pin(ComputeBackend::delete(self, r))
    }

    fn delete_member<'a>(&'a self, m: &'a MemberId) -> Answer<'a, ()> {
        Box::pin(ComputeBackend::delete_member(self, m))
    }

    fn observe<'a>(&'a self, r: &'a BackendRef) -> Answer<'a, Observed> {
        Box::pin(ComputeBackend::observe(self, r))
    }

    fn list<'a>(&'a self, owner: &'a InstallId) -> Answer<'a, Vec<(MemberId, BackendRef)>> {
        Box::pin(ComputeBackend::list(self, owner))
    }

    fn update_trust<'a>(&'a self, r: &'a BackendRef, t: &'a TrustMaterial) -> Answer<'a, ()> {
        Box::pin(ComputeBackend::update_trust(self, r, t))
    }

    fn renew_token<'a>(&'a self, r: &'a BackendRef, token: &'a MemberToken) -> Answer<'a, ()> {
        Box::pin(ComputeBackend::renew_token(self, r, token))
    }
}

/// Any backend. Each call goes to the backend it was made of, unchanged.
#[derive(Clone)]
pub struct AnyBackend(Arc<dyn Dyn>);

impl AnyBackend {
    /// `backend`, its type forgotten.
    #[must_use]
    pub fn new(backend: impl ComputeBackend + 'static) -> Self {
        Self(Arc::new(backend))
    }
}

impl fmt::Debug for AnyBackend {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("AnyBackend").field(&self.0.kind()).finish()
    }
}

// Through `self.0.as_ref()`: a call on the `Arc` itself is not the backend's.
impl ComputeBackend for AnyBackend {
    fn kind(&self) -> &'static str {
        self.0.as_ref().kind()
    }

    fn capabilities(&self) -> BackendCaps {
        self.0.as_ref().capabilities()
    }

    async fn validate(&self, spec: &MemberSpec) -> Result<(), BackendError> {
        self.0.as_ref().validate(spec).await
    }

    async fn create(&self, spec: &MemberSpec) -> Result<BackendRef, BackendError> {
        self.0.as_ref().create(spec).await
    }

    async fn start(&self, r: &BackendRef) -> Result<(), BackendError> {
        self.0.as_ref().start(r).await
    }

    async fn signal_stop(&self, r: &BackendRef) -> Result<(), BackendError> {
        self.0.as_ref().signal_stop(r).await
    }

    async fn stop(&self, r: &BackendRef, grace: Duration) -> Result<(), BackendError> {
        self.0.as_ref().stop(r, grace).await
    }

    async fn delete(&self, r: &BackendRef) -> Result<(), BackendError> {
        self.0.as_ref().delete(r).await
    }

    async fn delete_member(&self, m: &MemberId) -> Result<(), BackendError> {
        self.0.as_ref().delete_member(m).await
    }

    async fn observe(&self, r: &BackendRef) -> Result<Observed, BackendError> {
        self.0.as_ref().observe(r).await
    }

    async fn list(&self, owner: &InstallId) -> Result<Vec<(MemberId, BackendRef)>, BackendError> {
        self.0.as_ref().list(owner).await
    }

    async fn update_trust(&self, r: &BackendRef, t: &TrustMaterial) -> Result<(), BackendError> {
        self.0.as_ref().update_trust(r, t).await
    }

    async fn renew_token(&self, r: &BackendRef, token: &MemberToken) -> Result<(), BackendError> {
        self.0.as_ref().renew_token(r, token).await
    }
}
