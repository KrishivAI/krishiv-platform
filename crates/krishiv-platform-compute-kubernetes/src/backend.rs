// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! [`ComputeBackend`] over the Kubernetes API (computes.md section 5, TA2.4, TA2.5).
//!
//! - **The object**: one `KrishivCluster` of the engine's operator, named [`names::object`]; `create` writes the
//!   settings ConfigMap and the two Secrets first, then the object. The operator starts the server from the object's
//!   first pass, so the member starts at `create` and [`start`](ComputeBackend::start) only checks that it has not
//!   ended.
//! - **State**: `observe` reads `status` through [`life`]. One member is one run: the operator starts a server that
//!   ended again, without its sessions, so the first end it reports ends the member.
//! - **Stop**: `spec.drainGraceSeconds`, then `spec.suspend`, also for an ended member, whose server may run again.
//!   `stop` answers `Ok` only once no server runs and none will start. A Pod keeps the termination grace it was made
//!   with, so a shorter grace does not end a running server sooner: `platformd` has no right on Pods, on purpose.
//!   `stop` then answers `Unavailable` until the Pod's own grace is over, and the reconcile pass asks again.
//! - **Place**: [`Placement`] gives an organization's namespace and nodes. The reference names the namespace, so a member
//!   is found again without its organization. Where organizations have namespaces of their own, every write of a
//!   member's keys or tokens first checks that the namespace names the install and the organization, and that the
//!   object stays on the organization's nodes. One whose object does not is refused by `observe` too, so it gets no
//!   queries; it can still be stopped and deleted.
//! - **Files**: the operator mounts the ConfigMap and the Secrets as directories; the stand-ins for file paths in the
//!   engine settings become paths in them.
//! - **Not yet**: a Python environment, `run_as`, the compute-internal URL, a collector of the member's logs, and the
//!   Spark version, which no backend hands to the engine.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use krishiv_platform_compute_backend::{
    BackendCaps, BackendError, BackendRef, CLIENT_CA_PATH, ClientEndpoints, ComputeBackend,
    EngineArtifact, InstallId, MEMBER_TOKEN_PATH, MemberId, MemberSpec, MemberToken, Observed,
    ObservedState, TrustMaterial, check_client_ca, check_compute_internal,
};
use kube::api::ObjectMeta;
use serde_json::{Map, Value};
use uuid::Uuid;

use crate::cluster::{ApiError, Cluster};
use crate::engine_cluster::{
    INSTALL_LABEL, KrishivCluster, KrishivClusterSpec, Life, MEMBER_TOKEN_DIR, PodSettings,
    Resources, SETTINGS_DIR, TRUST_DIR, image_version, life, stopped,
};
use crate::placement::Placement;
use crate::{names, settings};

/// The backend's kind (`computes.backend`).
pub const KIND: &str = "kubernetes";
/// The member's Spark Connect port, on its Service.
pub const CONNECT_PORT: u16 = 15002;
/// The member's admin port (`/readyz`, the identity report), on its Service.
pub const ADMIN_PORT: u16 = crate::engine_cluster::ADMIN_PORT;
/// The label of the organization's id.
pub const ORG_LABEL: &str = "krishiv.ai/org";
/// The label of the workspace's id.
pub const WORKSPACE_LABEL: &str = "krishiv.ai/workspace";
/// The label of the compute's id.
pub const COMPUTE_LABEL: &str = "krishiv.ai/compute";
/// The label of the member's id.
pub const MEMBER_LABEL: &str = "krishiv.ai/member";
/// The label holding the id of the compute's owner.
pub const OWNER_LABEL: &str = "krishiv.ai/owner";
/// Kueue's label for the local queue a Pod waits in.
pub const QUEUE_LABEL: &str = "kueue.x-k8s.io/queue-name";

/// The `data` keys of the trust Secret.
const CERT_FILE: &str = "cert.pem";
const KEY_FILE: &str = "key.pem";
const KEYS_FILE: &str = "verification-keys.json";
const CLIENT_CA_FILE: &str = "client-ca.pem";
/// The `data` key of the member token's Secret.
const TOKEN_FILE: &str = "token";
/// The engine settings `platformd` writes for a member on its own host: here the operator sets them, or this backend
/// does with a path in the container.
const HOST_KEYS: [&str; 4] = [
    "krishiv.server.tls.certFile",
    "krishiv.server.tls.keyFile",
    "krishiv.spill.dir",
    settings::GROUPS_FILE_SETTING,
];
/// The engine settings the operator refuses, besides those of authentication: a key, or a family ending in `.`.
const REFUSED_KEYS: [&str; 2] = ["krishiv.server.tls.", "krishiv.server.shutdownTimeout"];
/// The longest drain grace the object takes.
const MAX_GRACE_SECS: u64 = 86_400;
/// How often a wait looks at the object.
const POLL: Duration = Duration::from_millis(500);
/// How long a wait goes on past the grace: the kill, and the operator's pass.
const END_WAIT: Duration = Duration::from_secs(30);

/// Where and how members run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KubernetesConfig {
    /// Whose members run where.
    pub placement: Placement,
    /// The `RuntimeClass` of the members' Pods; `None`: the cluster's default runtime.
    pub runtime_class: Option<String>,
    /// `spec.resources.ephemeralStorage` by size name.
    pub ephemeral_storage_bytes: BTreeMap<String, u64>,
    /// The ephemeral storage of a size not in the map.
    pub default_ephemeral_storage_bytes: u64,
    /// The drain grace an object is made with and a graceful stop keeps: no shorter than the reconcile pass's.
    /// [`ComputeBackend::stop`] writes its own, which only a Pod made later takes.
    pub drain_grace_seconds: u32,
    /// The Kueue local queue, when Kueue is present.
    pub queue_name: Option<String>,
}

/// The identity report of a member.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Identity {
    /// The member id the report names (CM-E1), when it names one.
    pub member: Option<MemberId>,
}

/// The identity probe: `Some` when the member at `admin` (`host:port` of its admin port) answers. `member` is the
/// member expected there, whose name its certificate is verified against.
pub trait ReadyProbe: Send + Sync {
    /// Probe once.
    fn probe(&self, admin: &str, member: MemberId)
    -> impl Future<Output = Option<Identity>> + Send;
}

/// The `kubernetes` backend (see the module doc).
#[derive(Debug)]
pub struct KubernetesBackend<C, P> {
    config: KubernetesConfig,
    install: InstallId,
    cluster: C,
    probe: P,
}

fn invalid(reason: impl Into<String>) -> BackendError {
    BackendError::Invalid {
        reason: reason.into(),
    }
}

fn unavailable(reason: impl Into<String>) -> BackendError {
    BackendError::Unavailable {
        reason: reason.into(),
    }
}

/// A 400 or 422 is the object's own fault and does not pass with time; everything else (no rights, quota, a
/// conflict, no answer) is retried.
fn api_error(e: ApiError) -> BackendError {
    match e {
        ApiError::Status {
            code: 400 | 422, ..
        } => invalid(e.to_string()),
        ApiError::Status { .. } | ApiError::Lost(_) => unavailable(e.to_string()),
    }
}

/// One member's place in the cluster.
#[derive(Debug, Clone, PartialEq, Eq)]
struct At {
    namespace: String,
    member: MemberId,
}

/// A namespace that can hold members.
struct Home {
    namespace: String,
    /// It has the install's label. One without it can be another install's, or not set up yet: `platformd` may have no
    /// rights there.
    labelled: bool,
}

/// The reference of `m`'s member in `namespace`.
#[must_use]
pub fn reference(m: MemberId, namespace: &str) -> BackendRef {
    let mut o = Map::new();
    o.insert("backend".into(), Value::from(KIND));
    o.insert("member".into(), Value::from(m.0.to_string()));
    o.insert("namespace".into(), Value::from(namespace));
    BackendRef::from_object(o)
}

fn labels(spec: &MemberSpec, install: InstallId) -> BTreeMap<String, String> {
    BTreeMap::from([
        (INSTALL_LABEL.to_owned(), install.0.to_string()),
        (ORG_LABEL.to_owned(), spec.org_id.to_string()),
        (WORKSPACE_LABEL.to_owned(), spec.workspace_id.to_string()),
        (COMPUTE_LABEL.to_owned(), spec.compute_id.to_string()),
        (OWNER_LABEL.to_owned(), spec.owner_id.to_string()),
        (MEMBER_LABEL.to_owned(), spec.member_id.0.to_string()),
    ])
}

fn trust_data(t: &TrustMaterial) -> BTreeMap<String, String> {
    BTreeMap::from([
        (CERT_FILE.to_owned(), t.certificate_pem.clone()),
        (KEY_FILE.to_owned(), t.private_key_pem.clone()),
        (KEYS_FILE.to_owned(), t.verification_keys.clone()),
        (CLIENT_CA_FILE.to_owned(), t.client_ca_pem.clone()),
    ])
}

fn token_data(token: &str) -> BTreeMap<String, String> {
    BTreeMap::from([(TOKEN_FILE.to_owned(), token.to_owned())])
}

/// The engine settings written to the ConfigMap, one per line: without [`HOST_KEYS`], with paths in the container for
/// the stand-ins, and with the resource groups document when the member has one.
fn engine_conf(spec: &MemberSpec) -> Result<String, BackendError> {
    check_client_ca(spec)?;
    check_compute_internal(spec, None)?;
    let client_ca = format!("{TRUST_DIR}/{CLIENT_CA_FILE}");
    let token = format!("{MEMBER_TOKEN_DIR}/{TOKEN_FILE}");
    let mut kept = Vec::with_capacity(spec.engine_config.len() + 1);
    for (key, value) in &spec.engine_config {
        if HOST_KEYS.contains(&key.as_str()) {
            continue;
        }
        let refused = REFUSED_KEYS
            .iter()
            .any(|r| key == r || (r.ends_with('.') && key.starts_with(r)));
        if refused || !settings::is_allowed_auth_key(key) {
            return Err(invalid(format!(
                "engine setting {key} is not allowed on a kubernetes member"
            )));
        }
        // The operator reads a line that starts with `#` as a comment.
        if key.starts_with('#') || key.contains(['=', '\n', '\r']) || value.contains(['\n', '\r']) {
            return Err(invalid(format!(
                "engine setting {key:?} does not fit on one line"
            )));
        }
        let value = value
            .replace(CLIENT_CA_PATH, &client_ca)
            .replace(MEMBER_TOKEN_PATH, &token);
        kept.push((key.clone(), value));
    }
    // The start value: this file is read-only for the member, and `platformd` replaces no document on Kubernetes.
    if spec.resource_groups.is_some() {
        kept.push((
            settings::GROUPS_FILE_SETTING.to_owned(),
            format!("{SETTINGS_DIR}/{}", settings::GROUPS_KEY),
        ));
    }
    // The operator refuses a key that stands twice; said here, the reason reaches the compute.
    let mut seen = BTreeSet::new();
    if let Some((key, _)) = kept.iter().find(|(key, _)| !seen.insert(key.as_str())) {
        return Err(invalid(format!("engine setting {key} is given twice")));
    }
    Ok(settings::engine_conf(&kept))
}

impl<C: Cluster, P: ReadyProbe> KubernetesBackend<C, P> {
    /// A backend for the install's members over `cluster`.
    #[must_use]
    pub fn new(config: KubernetesConfig, install: InstallId, cluster: C, probe: P) -> Self {
        Self {
            config,
            install,
            cluster,
            probe,
        }
    }

    /// The member and the namespace `r` names. A reference written before it named one is in the shared namespace.
    fn at(&self, r: &BackendRef) -> Result<At, BackendError> {
        let foreign = |reason: &str| BackendError::ForeignRef {
            reason: reason.to_owned(),
        };
        if r.get("backend").and_then(Value::as_str) != Some(KIND) {
            return Err(foreign("not a kubernetes reference"));
        }
        let member = r
            .get("member")
            .and_then(Value::as_str)
            .and_then(|s| Uuid::parse_str(s).ok())
            .map(MemberId)
            .ok_or_else(|| foreign("the reference names no member"))?;
        let namespace = match (r.get("namespace"), &self.config.placement) {
            (Some(Value::String(namespace)), _) if !namespace.is_empty() => namespace,
            (None, Placement::Shared { namespace }) => namespace,
            _ => return Err(foreign("the reference names no namespace")),
        };
        Ok(At {
            namespace: namespace.clone(),
            member,
        })
    }

    /// The namespaces that can hold members of `install`, by their names: one whose labels were changed still holds its
    /// members. One left from another prefix has no members `platformd` looks after, and perhaps no rights for it.
    async fn namespaces(&self, install: InstallId) -> Result<Vec<Home>, BackendError> {
        let placement = &self.config.placement;
        if let Placement::Shared { namespace } = placement {
            return Ok(vec![Home {
                namespace: namespace.clone(),
                labelled: true,
            }]);
        }
        let install = install.0.to_string();
        let found = self.cluster.namespaces().await.map_err(api_error)?;
        Ok(found
            .into_iter()
            .filter(|(name, _)| placement.names(name))
            .map(|(namespace, labels)| Home {
                namespace,
                labelled: labels.get(INSTALL_LABEL) == Some(&install),
            })
            .collect())
    }

    /// Refuses a namespace that is not `org`'s own. The names cannot collide; this catches a namespace made for
    /// something else, or not made yet, before a member's keys are written there. Retryable: it is mended in the
    /// cluster.
    async fn check_namespace(&self, namespace: &str, org: Uuid) -> Result<(), BackendError> {
        if matches!(self.config.placement, Placement::Shared { .. }) {
            return Ok(());
        }
        let found = self
            .cluster
            .namespace_labels(namespace)
            .await
            .map_err(api_error)?
            .ok_or_else(|| unavailable(format!("namespace {namespace} does not exist")))?;
        for (label, id) in [(INSTALL_LABEL, self.install.0), (ORG_LABEL, org)] {
            if found.get(label) != Some(&id.to_string()) {
                return Err(unavailable(format!(
                    "namespace {namespace} does not have the label {label}={id}"
                )));
            }
        }
        Ok(())
    }

    /// The organization `object` names, when `at` is that organization's place and the object stays on its nodes;
    /// else [`BackendError::ForeignRef`]. An object restored to another place, or without its node selector, is one.
    fn placed(&self, at: &At, object: &KrishivCluster) -> Result<Uuid, BackendError> {
        let placement = &self.config.placement;
        object
            .metadata
            .labels
            .as_ref()
            .and_then(|labels| labels.get(ORG_LABEL))
            .and_then(|org| Uuid::parse_str(org).ok())
            .filter(|org| {
                placement.namespace(*org) == at.namespace && placement.keeps(*org, &object.spec.pod)
            })
            .ok_or_else(|| BackendError::ForeignRef {
                reason: format!(
                    "{} in {} is not where its organization's members run",
                    names::object(&at.member),
                    at.namespace
                ),
            })
    }

    /// The labels for a new version of the member's Secrets, once its place is checked to be its organization's still.
    async fn writable(&self, at: &At) -> Result<BTreeMap<String, String>, BackendError> {
        let object = self.existing(at).await?;
        // The one namespace is everyone's; a reference may name the one of an earlier configuration.
        if matches!(self.config.placement, Placement::PerOrganization { .. }) {
            let org = self.placed(at, &object)?;
            self.check_namespace(&at.namespace, org).await?;
        }
        Ok(object.metadata.labels.unwrap_or_default())
    }

    /// The settings of `org`'s Pods.
    fn pod(&self, org: Uuid) -> PodSettings {
        PodSettings {
            runtime_class_name: self.config.runtime_class.clone(),
            ..self.config.placement.pod(org)
        }
    }

    /// The object `spec` asks for.
    fn object(&self, spec: &MemberSpec) -> Result<KrishivCluster, BackendError> {
        if spec.run_as.is_some() {
            return Err(invalid("the kubernetes backend takes no run_as user"));
        }
        if spec.environment_ref.is_some() {
            return Err(invalid(
                "the kubernetes backend does not run a Python environment yet",
            ));
        }
        let EngineArtifact::Image(image) = &spec.engine else {
            return Err(invalid(
                "the kubernetes backend runs an image, not a binary",
            ));
        };
        let Some(version) = image_version(image) else {
            return Err(invalid(format!(
                "image {image} does not name both a version and a digest"
            )));
        };
        let ephemeral = self
            .config
            .ephemeral_storage_bytes
            .get(&spec.size.name)
            .copied()
            .unwrap_or(self.config.default_ephemeral_storage_bytes);
        if spec.size.cpu_millis == 0 || spec.size.memory_bytes == 0 || ephemeral == 0 {
            return Err(invalid(format!("size {} is empty", spec.size.name)));
        }
        let m = spec.member_id;
        let mut object = KrishivCluster::new(
            &names::object(&m),
            KrishivClusterSpec {
                version: version.to_owned(),
                image: Some(image.clone()),
                resources: Resources::new(spec.size.cpu_millis, spec.size.memory_bytes, ephemeral),
                auth_secret: None,
                trust_secret: Some(names::trust_material(&m)),
                member_token_secret: Some(names::member_token(&m)),
                settings_config_map: Some(names::config(&m)),
                suspend: false,
                suspend_reason: None,
                drain_grace_seconds: i64::from(self.config.drain_grace_seconds),
                settings: BTreeMap::new(),
                pod: self.pod(spec.org_id),
            },
        );
        object.metadata.namespace = Some(self.config.placement.namespace(spec.org_id));
        let mut labels = labels(spec, self.install);
        if let Some(queue) = &self.config.queue_name {
            labels.insert(QUEUE_LABEL.to_owned(), queue.clone());
        }
        object.metadata.labels = Some(labels);
        Ok(object)
    }

    fn is_ours(&self, object: &KrishivCluster, m: MemberId) -> bool {
        let label = |k: &str| object.metadata.labels.as_ref().and_then(|l| l.get(k));
        label(INSTALL_LABEL) == Some(&self.install.0.to_string())
            && label(MEMBER_LABEL) == Some(&m.0.to_string())
    }

    /// The member's object; one of another install or member under its name is [`BackendError::ForeignRef`].
    async fn get(&self, at: &At) -> Result<Option<KrishivCluster>, BackendError> {
        let found = self
            .cluster
            .compute(&at.namespace, &names::object(&at.member))
            .await
            .map_err(api_error)?;
        match found {
            Some(object) if !self.is_ours(&object, at.member) => Err(BackendError::ForeignRef {
                reason: format!("{} is not this install's member", names::object(&at.member)),
            }),
            other => Ok(other),
        }
    }

    async fn write_all(
        &self,
        at: &At,
        spec: &MemberSpec,
        object: &KrishivCluster,
    ) -> Result<(), BackendError> {
        let m = spec.member_id;
        let labels = labels(spec, self.install);
        let mut conf = BTreeMap::from([(settings::ENGINE_CONF_KEY.to_owned(), engine_conf(spec)?)]);
        // The document is not secret: it rides in the settings ConfigMap, whose directory the server reads.
        if let Some(groups) = &spec.resource_groups {
            conf.insert(settings::GROUPS_KEY.to_owned(), groups.clone());
        }
        self.cluster
            .apply_config(&at.namespace, &names::config(&m), &labels, conf)
            .await
            .map_err(api_error)?;
        for (name, data) in [
            (names::trust_material(&m), trust_data(&spec.trust)),
            (
                names::member_token(&m),
                token_data(spec.trust.member_token.expose()),
            ),
        ] {
            self.cluster
                .apply_secret(&at.namespace, &name, &labels, data)
                .await
                .map_err(api_error)?;
        }
        self.cluster.apply_compute(object).await.map_err(api_error)
    }

    /// Removes the member's ConfigMap and Secrets: those with its labels, never another's of the same name.
    async fn remove_settings(&self, at: &At) -> Result<(), BackendError> {
        let m = at.member;
        let owner = BTreeMap::from([
            (INSTALL_LABEL.to_owned(), self.install.0.to_string()),
            (MEMBER_LABEL.to_owned(), m.0.to_string()),
        ]);
        for name in [
            names::trust_material(&m),
            names::member_token(&m),
            // Members made for the platform's own operator had one.
            names::collector_token(&m),
        ] {
            self.cluster
                .delete_secret(&at.namespace, &name, &owner)
                .await
                .map_err(api_error)?;
        }
        self.cluster
            .delete_config(&at.namespace, &names::config(&m), &owner)
            .await
            .map_err(api_error)
    }

    /// Deletes the object, waits until it is gone (its Pod first, by the foreground delete), then removes its
    /// ConfigMap and Secrets.
    async fn remove(&self, at: &At) -> Result<(), BackendError> {
        if let Some(object) = self.get(at).await? {
            let grace = u64::try_from(object.spec.drain_grace_seconds).unwrap_or(0);
            let name = names::object(&at.member);
            self.cluster
                .delete_compute(&at.namespace, &name)
                .await
                .map_err(api_error)?;
            let until = tokio::time::Instant::now() + Duration::from_secs(grace) + END_WAIT;
            while self.get(at).await?.is_some() {
                if tokio::time::Instant::now() >= until {
                    return Err(unavailable(format!(
                        "member {}: its object is still there",
                        at.member
                    )));
                }
                tokio::time::sleep(POLL).await;
            }
        }
        self.remove_settings(at).await
    }

    /// Writes `suspend`, and the drain grace when one is given.
    async fn suspend(
        &self,
        mut object: KrishivCluster,
        grace_seconds: Option<i64>,
    ) -> Result<(), BackendError> {
        let grace = grace_seconds.unwrap_or(object.spec.drain_grace_seconds);
        if object.spec.suspend && object.spec.drain_grace_seconds == grace {
            return Ok(());
        }
        object.spec.suspend = true;
        object
            .spec
            .suspend_reason
            .get_or_insert_with(|| "Spec".to_owned());
        object.spec.drain_grace_seconds = grace;
        // An apply carries only what `platformd` owns: no status, no server-written metadata.
        object.status = None;
        object.metadata = ObjectMeta {
            name: object.metadata.name,
            namespace: object.metadata.namespace,
            labels: object.metadata.labels,
            // With the uid, an object deleted since the read is not created again.
            uid: object.metadata.uid,
            ..ObjectMeta::default()
        };
        self.cluster.apply_compute(&object).await.map_err(api_error)
    }

    /// The member's object, checked to exist.
    async fn existing(&self, at: &At) -> Result<KrishivCluster, BackendError> {
        self.get(at).await?.ok_or(BackendError::NotFound(at.member))
    }
}

impl<C: Cluster, P: ReadyProbe> ComputeBackend for KubernetesBackend<C, P> {
    fn kind(&self) -> &'static str {
        KIND
    }

    fn capabilities(&self) -> BackendCaps {
        BackendCaps {
            start_stop: true,
            resize_in_place: false,
            queueing: self.config.queue_name.is_some(),
            // Nothing reads a member's logs until the collector is wired.
            logs: false,
            claim: false,
            survives_platformd_restart: true,
            limits_enforced: true,
            separates_customer_code: true,
        }
    }

    async fn validate(&self, spec: &MemberSpec) -> Result<(), BackendError> {
        self.object(spec)?;
        engine_conf(spec).map(drop)
    }

    async fn create(&self, spec: &MemberSpec) -> Result<BackendRef, BackendError> {
        let at = At {
            namespace: self.config.placement.namespace(spec.org_id),
            member: spec.member_id,
        };
        let made = reference(at.member, &at.namespace);
        // First: in a namespace that is not made yet, `platformd` has no rights, and a read there only says 403.
        self.check_namespace(&at.namespace, spec.org_id).await?;
        if let Some(found) = self.get(&at).await? {
            // Made by an earlier call, or put there by someone: only one with this place and runtime is the answer.
            let same = self.placed(&at, &found) == Ok(spec.org_id)
                && found.spec.pod == self.pod(spec.org_id);
            return same.then_some(made).ok_or_else(|| {
                invalid(format!(
                    "{} is there already, for another organization, other nodes or another runtime",
                    names::object(&at.member)
                ))
            });
        }
        let object = self.object(spec)?;
        match self.write_all(&at, spec, &object).await {
            Ok(()) => Ok(made),
            Err(e) => {
                // Refused for good: the private key does not stay behind. A retry keeps what it wrote.
                if !e.is_retryable() {
                    // The refusal is the answer; `delete_member` removes what a failed cleanup left.
                    self.remove_settings(&at).await.ok();
                }
                Err(e)
            }
        }
    }

    async fn start(&self, r: &BackendRef) -> Result<(), BackendError> {
        let at = self.at(r)?;
        let object = self.existing(&at).await?;
        if object.spec.suspend || matches!(life(&object), Life::Ended { .. }) {
            return Err(invalid("member_ended"));
        }
        Ok(())
    }

    async fn signal_stop(&self, r: &BackendRef) -> Result<(), BackendError> {
        let at = self.at(r)?;
        let object = self.existing(&at).await?;
        // A refused member has no Pod, but the operator could still start it later: it is suspended too.
        if object.spec.suspend && stopped(&object) {
            return Ok(());
        }
        self.suspend(object, None).await
    }

    async fn stop(&self, r: &BackendRef, grace: Duration) -> Result<(), BackendError> {
        let at = self.at(r)?;
        let object = self.existing(&at).await?;
        if object.spec.suspend && stopped(&object) {
            return Ok(());
        }
        let seconds = grace.as_secs().clamp(1, MAX_GRACE_SECS);
        // The maximum fits.
        self.suspend(object, Some(i64::try_from(seconds).unwrap_or(i64::MAX)))
            .await?;
        let until = tokio::time::Instant::now() + grace + END_WAIT;
        loop {
            match self.get(&at).await? {
                Some(object) if !stopped(&object) => {}
                _ => return Ok(()),
            }
            if tokio::time::Instant::now() >= until {
                return Err(unavailable(format!(
                    "member {}: it has not ended",
                    at.member
                )));
            }
            tokio::time::sleep(POLL).await;
        }
    }

    async fn delete(&self, r: &BackendRef) -> Result<(), BackendError> {
        self.remove(&self.at(r)?).await
    }

    async fn delete_member(&self, m: &MemberId) -> Result<(), BackendError> {
        let mut failed = None;
        for home in self.namespaces(self.install).await? {
            let at = At {
                namespace: home.namespace,
                member: *m,
            };
            if !home.labelled {
                let name = names::object(m);
                let asked = self.cluster.compute(&at.namespace, &name).await;
                if matches!(asked, Err(ApiError::Status { code: 403, .. })) {
                    continue;
                }
            }
            match self.remove(&at).await {
                // Another install's object of that name: nothing of ours is held, and its Secrets are not ours.
                Ok(()) | Err(BackendError::ForeignRef { .. }) => {}
                // The member may be in one of the others.
                Err(e) => failed = failed.or(Some(e)),
            }
        }
        failed.map_or(Ok(()), Err)
    }

    async fn observe(&self, r: &BackendRef) -> Result<Observed, BackendError> {
        let at = self.at(r)?;
        let mut seen = Observed {
            state: ObservedState::Absent,
            address: None,
            client_endpoints: ClientEndpoints::default(),
            ready_at: None,
            finished_at: None,
            reported_member: None,
            writer_lost: None,
            last_output: None,
        };
        let Some(object) = self.get(&at).await? else {
            return Ok(seen);
        };
        let life = life(&object);
        // A live member outside its organization's place gets no more queries: the pass stops it and deletes it. An ended
        // one says how it ended.
        if matches!(self.config.placement, Placement::PerOrganization { .. })
            && !matches!(life, Life::Ended { .. })
        {
            self.placed(&at, &object)?;
        }
        match life {
            Life::Created => seen.state = ObservedState::Created,
            Life::Starting => seen.state = ObservedState::Starting,
            Life::Ready { since } => {
                seen.ready_at = since.map(|t| t.0);
                let host = format!("{}.{}.svc", names::object(&at.member), at.namespace);
                seen.address = Some(format!("{host}:{CONNECT_PORT}"));
                match self
                    .probe
                    .probe(&format!("{host}:{ADMIN_PORT}"), at.member)
                    .await
                {
                    Some(identity) => {
                        seen.state = ObservedState::Running;
                        seen.reported_member = identity.member;
                    }
                    None => seen.state = ObservedState::Starting,
                }
            }
            Life::Ended {
                code,
                ready_at,
                finished_at,
            } => {
                seen.state = ObservedState::Exited { code };
                seen.ready_at = ready_at.map(|t| t.0);
                seen.finished_at = finished_at.map(|t| t.0);
            }
        }
        Ok(seen)
    }

    async fn list(&self, owner: &InstallId) -> Result<Vec<(MemberId, BackendRef)>, BackendError> {
        let mut found = Vec::new();
        let install = owner.0.to_string();
        for Home {
            namespace,
            labelled,
        } in self.namespaces(*owner).await?
        {
            let asked = self.cluster.computes(&namespace, &install);
            let objects = match asked.await {
                Err(ApiError::Status { code: 403, .. }) if !labelled => continue,
                answer => answer.map_err(api_error)?,
            };
            found.extend(objects.into_iter().filter_map(|object| {
                let label = object.metadata.labels.as_ref()?.get(MEMBER_LABEL)?;
                let m = MemberId(Uuid::parse_str(label).ok()?);
                Some((m, reference(m, &namespace)))
            }));
        }
        Ok(found)
    }

    async fn update_trust(&self, r: &BackendRef, t: &TrustMaterial) -> Result<(), BackendError> {
        let at = self.at(r)?;
        let labels = self.writable(&at).await?;
        self.cluster
            .apply_secret(
                &at.namespace,
                &names::trust_material(&at.member),
                &labels,
                trust_data(t),
            )
            .await
            .map_err(api_error)?;
        self.cluster
            .apply_secret(
                &at.namespace,
                &names::member_token(&at.member),
                &labels,
                token_data(t.member_token.expose()),
            )
            .await
            .map_err(api_error)
    }

    async fn renew_token(&self, r: &BackendRef, token: &MemberToken) -> Result<(), BackendError> {
        let at = self.at(r)?;
        let labels = self.writable(&at).await?;
        self.cluster
            .apply_secret(
                &at.namespace,
                &names::member_token(&at.member),
                &labels,
                token_data(token.expose()),
            )
            .await
            .map_err(api_error)
    }
}
