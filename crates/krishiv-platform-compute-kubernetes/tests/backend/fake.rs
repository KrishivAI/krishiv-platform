// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! An in-memory cluster that acts as the API server and the operator do.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use k8s_openapi::apimachinery::pkg::apis::meta::v1::{Condition, Time};
use k8s_openapi::jiff::Timestamp;
use krishiv_platform_compute_backend::{
    BackendError, BackendRef, MemberId, MemberToken, TrustMaterial,
};
use krishiv_platform_compute_conformance::{Crash, Inspect, Pause};
use krishiv_platform_compute_kubernetes::backend::{Identity, ReadyProbe};
use krishiv_platform_compute_kubernetes::cluster::{ApiError, Cluster};
use krishiv_platform_compute_kubernetes::engine_cluster::{Coordinator, KrishivCluster, ServerEnd};
use uuid::Uuid;

pub(crate) type Data = BTreeMap<String, String>;
/// A namespace and a name in it.
pub(crate) type Key = (String, String);

/// A ConfigMap or a Secret.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Held {
    pub(crate) labels: Data,
    pub(crate) data: Data,
}

#[derive(Default)]
pub(crate) struct State {
    pub(crate) objects: BTreeMap<Key, KrishivCluster>,
    pub(crate) configs: BTreeMap<Key, Held>,
    pub(crate) secrets: BTreeMap<Key, Held>,
    /// The operator does nothing.
    pub(crate) stalled: bool,
    /// The next object apply fails with this code.
    pub(crate) refuse: Option<u16>,
    /// The object is deleted by someone else right after the next read of it.
    pub(crate) vanish: bool,
    /// Secret deletes fail.
    pub(crate) keep_secrets: bool,
    /// Objects created, for their uids.
    pub(crate) created: u32,
    /// The namespaces and their labels.
    pub(crate) namespaces: BTreeMap<String, Data>,
    /// The namespaces `platformd` has no rights in.
    pub(crate) closed: BTreeSet<String>,
    /// Every write of an object, a ConfigMap or a Secret, also of one that is gone since.
    pub(crate) written: Vec<Key>,
}

impl State {
    /// `platformd` has rights only in the organizations' namespaces: elsewhere the answer is 403, not 404.
    fn allowed(&self, namespace: &str) -> Result<(), ApiError> {
        let unknown = !self.namespaces.is_empty() && !self.namespaces.contains_key(namespace);
        if unknown || self.closed.contains(namespace) {
            return Err(ApiError::Status {
                code: 403,
                message: format!("forbidden in the namespace {namespace}"),
            });
        }
        Ok(())
    }
}

impl Held {
    fn is_of(&self, owner: &Data) -> bool {
        owner.iter().all(|(k, v)| self.labels.get(k) == Some(v))
    }
}

#[derive(Clone, Default)]
pub(crate) struct Fake(pub(crate) Arc<Mutex<State>>);

impl Fake {
    pub(crate) fn state(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// One operator pass over `object`.
    fn reconcile(object: &mut KrishivCluster) {
        let now = || Time(Timestamp::now());
        let mut status = object.status.clone().unwrap_or_default();
        status.observed_generation = object.metadata.generation;
        if object.spec.suspend {
            if let Some(server) = status.coordinators.pop() {
                status.last_end = Some(end(server, 0));
            }
        } else if status.coordinators.is_empty() {
            status.coordinators.push(server(0));
        }
        let suspended = object.spec.suspend;
        status.conditions = vec![Condition {
            type_: "Ready".to_owned(),
            status: if suspended { "False" } else { "True" }.to_owned(),
            reason: if suspended { "Suspended" } else { "Serving" }.to_owned(),
            message: String::new(),
            last_transition_time: now(),
            observed_generation: object.metadata.generation,
        }];
        object.status = Some(status);
    }

    /// The server is killed, and the operator starts it again.
    pub(crate) fn crash(&self, key: &Key) {
        if let Some(status) = self
            .state()
            .objects
            .get_mut(key)
            .and_then(|o| o.status.as_mut())
            && let Some(killed) = status.coordinators.pop()
        {
            status.last_end = Some(end(killed, 137));
            status.coordinators.push(server(1));
        }
    }
}

/// Run `n` of a server, answering.
pub(crate) fn server(n: u8) -> Coordinator {
    Coordinator {
        process: Some(format!("u/{n}")),
        ready: true,
        ready_at: Some(Time(Timestamp::now())),
    }
}

pub(crate) fn end(server: Coordinator, code: i32) -> ServerEnd {
    ServerEnd {
        process: server.process.unwrap_or_default(),
        ready_at: server.ready_at,
        finished_at: Some(Time(Timestamp::now())),
        exit_code: Some(code),
        reason: None,
    }
}

pub(crate) fn label(object: &KrishivCluster, key: &str) -> Option<String> {
    object.metadata.labels.as_ref()?.get(key).cloned()
}

pub(crate) fn key(namespace: &str, name: &str) -> Key {
    (namespace.to_owned(), name.to_owned())
}

impl Cluster for Fake {
    async fn namespace_labels(&self, namespace: &str) -> Result<Option<Data>, ApiError> {
        Ok(self.state().namespaces.get(namespace).cloned())
    }

    async fn namespaces(&self, install: &str) -> Result<Vec<(String, Data)>, ApiError> {
        let state = self.state();
        let ours = |l: &Data| l.get("krishiv.ai/install").is_some_and(|v| v == install);
        let found = state.namespaces.iter().filter(|(_, labels)| ours(labels));
        Ok(found.map(|(n, l)| (n.clone(), l.clone())).collect())
    }

    async fn compute(
        &self,
        namespace: &str,
        name: &str,
    ) -> Result<Option<KrishivCluster>, ApiError> {
        let mut state = self.state();
        state.allowed(namespace)?;
        let found = state.objects.get(&key(namespace, name)).cloned();
        if std::mem::take(&mut state.vanish) {
            state.objects.remove(&key(namespace, name));
        }
        Ok(found)
    }

    async fn computes(
        &self,
        namespace: &str,
        install: &str,
    ) -> Result<Vec<KrishivCluster>, ApiError> {
        let state = self.state();
        state.allowed(namespace)?;
        Ok(state
            .objects
            .iter()
            .filter(|((home, _), _)| home == namespace)
            .filter(|(_, o)| label(o, "krishiv.ai/install").is_some_and(|v| v == install))
            .map(|(_, o)| o.clone())
            .collect())
    }

    async fn apply_compute(&self, object: &KrishivCluster) -> Result<(), ApiError> {
        let mut state = self.state();
        if let Some(code) = state.refuse.take() {
            return Err(ApiError::Status {
                code,
                message: "refused".to_owned(),
            });
        }
        let stalled = state.stalled;
        let name = object.metadata.name.clone().unwrap_or_default();
        let namespace = object.metadata.namespace.clone().unwrap_or_default();
        state.allowed(&namespace)?;
        let at = (namespace, name);
        state.written.push(at.clone());
        state.created += 1;
        let fresh = state.created.to_string();
        let held = state.objects.get(&at);
        // As the API server: an apply that names a uid never creates.
        if object.metadata.uid.is_some()
            && held.and_then(|h| h.metadata.uid.as_ref()) != object.metadata.uid.as_ref()
        {
            return Err(ApiError::Status {
                code: 409,
                message: "uid".to_owned(),
            });
        }
        let uid = held.and_then(|h| h.metadata.uid.clone()).unwrap_or(fresh);
        let generation = held.and_then(|h| h.metadata.generation).unwrap_or(0);
        let changed = held.is_none_or(|h| h.spec != object.spec);
        let mut written = object.clone();
        written.status = held.and_then(|h| h.status.clone());
        written.metadata.generation = Some(generation + i64::from(changed));
        written.metadata.uid = Some(uid);
        if !stalled {
            Self::reconcile(&mut written);
        }
        state.objects.insert(at, written);
        Ok(())
    }

    async fn delete_compute(&self, namespace: &str, name: &str) -> Result<(), ApiError> {
        let mut state = self.state();
        state.allowed(namespace)?;
        state.objects.remove(&key(namespace, name));
        Ok(())
    }

    async fn apply_config(
        &self,
        namespace: &str,
        name: &str,
        labels: &Data,
        data: Data,
    ) -> Result<(), ApiError> {
        let mut state = self.state();
        state.allowed(namespace)?;
        state.written.push(key(namespace, name));
        let labels = labels.clone();
        state
            .configs
            .insert(key(namespace, name), Held { labels, data });
        Ok(())
    }

    async fn apply_secret(
        &self,
        namespace: &str,
        name: &str,
        labels: &Data,
        data: Data,
    ) -> Result<(), ApiError> {
        let mut state = self.state();
        state.allowed(namespace)?;
        state.written.push(key(namespace, name));
        let labels = labels.clone();
        state
            .secrets
            .insert(key(namespace, name), Held { labels, data });
        Ok(())
    }

    async fn delete_config(
        &self,
        namespace: &str,
        name: &str,
        owner: &Data,
    ) -> Result<(), ApiError> {
        let mut state = self.state();
        state.allowed(namespace)?;
        let at = key(namespace, name);
        if state.configs.get(&at).is_some_and(|c| c.is_of(owner)) {
            state.configs.remove(&at);
        }
        Ok(())
    }

    async fn delete_secret(
        &self,
        namespace: &str,
        name: &str,
        owner: &Data,
    ) -> Result<(), ApiError> {
        if self.state().keep_secrets {
            return Err(ApiError::Status {
                code: 503,
                message: "secret delete".to_owned(),
            });
        }
        let mut state = self.state();
        state.allowed(namespace)?;
        let at = key(namespace, name);
        if state.secrets.get(&at).is_some_and(|s| s.is_of(owner)) {
            state.secrets.remove(&at);
        }
        Ok(())
    }
}

/// Every member answers with the identity its object's name stands for.
pub(crate) struct Probe(pub(crate) Fake);

impl ReadyProbe for Probe {
    async fn probe(&self, admin: &str, _: MemberId) -> Option<Identity> {
        let mut host = admin.split('.');
        let name = host.next()?;
        let at = key(host.next()?, name);
        let state = self.0.state();
        let member = Uuid::parse_str(&label(state.objects.get(&at)?, "krishiv.ai/member")?).ok()?;
        Some(Identity {
            member: Some(MemberId(member)),
        })
    }
}

/// Where the object `r` names is.
pub(crate) fn object_key(r: &BackendRef) -> Option<Key> {
    let id = Uuid::parse_str(r.get("member")?.as_str()?).ok()?;
    let name = krishiv_platform_compute_kubernetes::names::object(&MemberId(id));
    Some(key(r.get("namespace")?.as_str()?, &name))
}

pub(crate) struct Seen(pub(crate) Fake);

impl Inspect for Seen {
    async fn trust(&self, r: &BackendRef) -> Option<TrustMaterial> {
        let (home, name) = object_key(r)?;
        let state = self.0.state();
        let secret = |kind: &str| {
            let at = key(&home, &format!("{name}-{kind}"));
            state.secrets.get(&at).map(|s| &s.data)
        };
        let (material, token) = (secret("trust")?, secret("tok")?);
        Some(TrustMaterial {
            verification_keys: material.get("verification-keys.json")?.clone(),
            certificate_pem: material.get("cert.pem")?.clone(),
            private_key_pem: material.get("key.pem")?.clone(),
            client_ca_pem: material.get("client-ca.pem")?.clone(),
            member_token: MemberToken::new(token.get("token")?.clone()),
        })
    }

    async fn process(&self, r: &BackendRef) -> Option<String> {
        let at = object_key(r)?;
        let state = self.0.state();
        let status = state.objects.get(&at)?.status.as_ref()?;
        let server = status.coordinators.first().filter(|c| c.ready)?;
        Some(format!("{}/{}", at.1, server.process.as_ref()?))
    }
}

pub(crate) struct Kill(pub(crate) Fake);

impl Crash for Kill {
    async fn crash(&self, r: &BackendRef) {
        if let Some(at) = object_key(r) {
            self.0.crash(&at);
        }
    }
}

pub(crate) struct Yield;

impl Pause for Yield {
    async fn pause(&self) {
        tokio::task::yield_now().await;
    }

    fn start_refused(&self, step: &'static str, error: &BackendError) {
        eprintln!("{step}: refused, tried again: {error}");
    }
}
