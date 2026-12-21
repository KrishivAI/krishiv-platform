// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! [`ComputeBackend`] over the Kubernetes API (computes.md section 5, TA2.4, TA2.5).
//!
//! - **The object**: one `KrishivCompute` named [`names::object`]; `create` writes the settings ConfigMap and the
//!   three Secrets first, then the object. The operator makes the Pod from the object's first pass, so the member
//!   starts at `create` and [`start`](ComputeBackend::start) only checks that it has not ended.
//! - **State**: `observe` reads `status`, and only when `observedGeneration` is the object's own generation: an
//!   older status of a live object reads as starting.
//! - **Stop**: `spec.drainGraceSeconds`, then `spec.suspend`. The operator never un-suspends; `stop` answers `Ok`
//!   only once the status says the member ended.
//! - **The collector's token**: the trait hands the backend no collector token, so its Secret holds an empty one
//!   until the collector is wired.
//! - **Not yet**: a Python environment (the object needs the archive's hashes, which [`MemberSpec`] does not carry),
//!   `run_as`, and the compute-internal URL (the operator does not take it yet).

use std::collections::BTreeMap;
use std::time::Duration;

use krishiv_platform_compute_backend::{
    BackendCaps, BackendError, BackendRef, ClientEndpoints, ComputeBackend, EngineArtifact,
    InstallId, MemberId, MemberSpec, MemberToken, Observed, ObservedState, TrustMaterial,
    check_client_ca, check_compute_internal,
};
use kube::api::ObjectMeta;
use serde_json::{Map, Value};
use uuid::Uuid;

use crate::cluster::{ApiError, Cluster};
use crate::crd::{
    INSTALL_LABEL, KrishivCompute, KrishivComputeSpec, KrishivComputeStatus, Phase, Size, TrustRefs,
};
use crate::{names, settings};

/// The backend's kind (`computes.backend`).
pub const KIND: &str = "kubernetes";
/// The member's Spark Connect port, on its Service.
pub const CONNECT_PORT: u16 = 15002;
/// The member's admin port (`/readyz`, the identity report), on its Service.
pub const ADMIN_PORT: u16 = 4040;
/// The label of the organization's id.
pub const ORG_LABEL: &str = "krishiv.ai/org";
/// The label of the workspace's id.
pub const WORKSPACE_LABEL: &str = "krishiv.ai/workspace";
/// The label of the compute's id.
pub const COMPUTE_LABEL: &str = "krishiv.ai/compute";
/// The label of the member's id; the operator requires it to equal `spec.memberId`.
pub const MEMBER_LABEL: &str = "krishiv.ai/member";
/// The label holding the id of the compute's owner.
pub const OWNER_LABEL: &str = "krishiv.ai/owner";

/// The `data` keys of the trust Secret.
const CERT_FILE: &str = "cert.pem";
const KEY_FILE: &str = "key.pem";
const KEYS_FILE: &str = "verification-keys.json";
const CLIENT_CA_FILE: &str = "client-ca.pem";
/// The `data` key of both token Secrets.
const TOKEN_FILE: &str = "token";
/// The engine settings the operator sets itself.
const OPERATOR_KEYS: [&str; 3] = [
    "krishiv.server.tls.certFile",
    "krishiv.server.tls.keyFile",
    "krishiv.spill.dir",
];
/// The longest drain grace the object takes.
const MAX_GRACE_SECS: u64 = 86_400;
/// How often a wait looks at the object.
const POLL: Duration = Duration::from_millis(500);
/// How long a wait goes on past the grace: the kill, and the operator's pass.
const END_WAIT: Duration = Duration::from_secs(30);

/// Where and how members run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KubernetesConfig {
    /// The compute namespace.
    pub namespace: String,
    /// `spec.size.ephemeralStorageBytes` by size name.
    pub ephemeral_storage_bytes: BTreeMap<String, u64>,
    /// The ephemeral storage of a size not in the map.
    pub default_ephemeral_storage_bytes: u64,
    /// The drain grace an object is made with and a graceful stop keeps: no shorter than the reconcile pass's.
    /// [`ComputeBackend::stop`] writes its own.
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

fn member_of(r: &BackendRef) -> Result<MemberId, BackendError> {
    let foreign = |reason: &str| BackendError::ForeignRef {
        reason: reason.to_owned(),
    };
    if r.get("backend").and_then(Value::as_str) != Some(KIND) {
        return Err(foreign("not a kubernetes reference"));
    }
    r.get("member")
        .and_then(Value::as_str)
        .and_then(|s| Uuid::parse_str(s).ok())
        .map(MemberId)
        .ok_or_else(|| foreign("the reference names no member"))
}

/// The reference of `m`'s member.
#[must_use]
pub fn reference(m: MemberId) -> BackendRef {
    let mut o = Map::new();
    o.insert("backend".into(), Value::from(KIND));
    o.insert("member".into(), Value::from(m.0.to_string()));
    BackendRef::from_object(o)
}

/// The status, when it was written for the object's current spec.
fn current_status(object: &KrishivCompute) -> Option<&KrishivComputeStatus> {
    object
        .status
        .as_ref()
        .filter(|s| s.observed_generation == object.metadata.generation)
}

fn phase(status: &KrishivComputeStatus) -> Phase {
    status.phase.as_deref().map_or(Phase::Pending, Phase::parse)
}

/// Whether the current status says the member ended: an ended object is never made to run again.
fn ended(object: &KrishivCompute) -> bool {
    current_status(object).is_some_and(|s| matches!(phase(s), Phase::Exited | Phase::Refused))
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

/// The engine settings written to the ConfigMap: without the operator's own keys, one per line.
fn engine_conf(spec: &MemberSpec) -> Result<String, BackendError> {
    check_client_ca(spec)?;
    check_compute_internal(spec, None)?;
    let mut kept = Vec::with_capacity(spec.engine_config.len());
    for (key, value) in &spec.engine_config {
        if OPERATOR_KEYS.contains(&key.as_str()) {
            continue;
        }
        if !settings::is_allowed_auth_key(key) {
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
        kept.push((key.clone(), value.clone()));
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

    /// The object `spec` asks for.
    fn object(&self, spec: &MemberSpec) -> Result<KrishivCompute, BackendError> {
        if spec.run_as.is_some() {
            return Err(invalid("the kubernetes backend takes no run_as user"));
        }
        if spec.environment_ref.is_some() {
            return Err(invalid(
                "the kubernetes backend does not run a Python environment yet",
            ));
        }
        // `resource_groups` is not given to the member yet: every spec carries one, and the engine must be able to
        // replace the file, which a mounted secret is not. Until then the member starts with no groups.
        let EngineArtifact::Image(image) = &spec.engine else {
            return Err(invalid(
                "the kubernetes backend runs an image, not a binary",
            ));
        };
        if !image.contains("@sha256:") {
            return Err(invalid(format!("image {image} is not pinned by digest")));
        }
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
        let mut object = KrishivCompute::new(
            &names::object(&m),
            KrishivComputeSpec {
                member_id: m.0.to_string(),
                image: image.clone(),
                spark_version: spec.spark_version.clone(),
                workers: 0,
                managed_by: None,
                size: Size {
                    cpu_millis: spec.size.cpu_millis,
                    memory_bytes: spec.size.memory_bytes,
                    ephemeral_storage_bytes: ephemeral,
                },
                engine_config_ref: names::config(&m),
                trust: TrustRefs {
                    material_ref: names::trust_material(&m),
                    member_token_ref: names::member_token(&m),
                    collector_token_ref: names::collector_token(&m),
                },
                environment_ref: None,
                drain_grace_seconds: self.config.drain_grace_seconds,
                suspend: false,
                suspend_reason: None,
                queue_name: self.config.queue_name.clone(),
            },
        );
        object.metadata.namespace = Some(self.config.namespace.clone());
        object.metadata.labels = Some(labels(spec, self.install));
        Ok(object)
    }

    fn is_ours(&self, object: &KrishivCompute, m: MemberId) -> bool {
        let label = |k: &str| object.metadata.labels.as_ref().and_then(|l| l.get(k));
        label(INSTALL_LABEL) == Some(&self.install.0.to_string())
            && label(MEMBER_LABEL) == Some(&m.0.to_string())
    }

    /// The member's object; one of another install or member under its name is [`BackendError::ForeignRef`].
    async fn get(&self, m: MemberId) -> Result<Option<KrishivCompute>, BackendError> {
        let found = self
            .cluster
            .compute(&names::object(&m))
            .await
            .map_err(api_error)?;
        match found {
            Some(object) if !self.is_ours(&object, m) => Err(BackendError::ForeignRef {
                reason: format!("{} is not this install's member", names::object(&m)),
            }),
            other => Ok(other),
        }
    }

    async fn write_all(
        &self,
        spec: &MemberSpec,
        object: &KrishivCompute,
    ) -> Result<(), BackendError> {
        let m = spec.member_id;
        let labels = labels(spec, self.install);
        let conf = BTreeMap::from([(settings::ENGINE_CONF_KEY.to_owned(), engine_conf(spec)?)]);
        self.cluster
            .apply_config(&names::config(&m), &labels, conf)
            .await
            .map_err(api_error)?;
        for (name, data) in [
            (names::trust_material(&m), trust_data(&spec.trust)),
            (
                names::member_token(&m),
                token_data(spec.trust.member_token.expose()),
            ),
            (names::collector_token(&m), token_data("")),
        ] {
            self.cluster
                .apply_secret(&name, &labels, data)
                .await
                .map_err(api_error)?;
        }
        self.cluster.apply_compute(object).await.map_err(api_error)
    }

    async fn remove_settings(&self, m: MemberId) -> Result<(), BackendError> {
        for name in [
            names::trust_material(&m),
            names::member_token(&m),
            names::collector_token(&m),
        ] {
            self.cluster.delete_secret(&name).await.map_err(api_error)?;
        }
        self.cluster
            .delete_config(&names::config(&m))
            .await
            .map_err(api_error)
    }

    /// Deletes the object, waits until it is gone (its Pod first, by the foreground delete), then removes its
    /// ConfigMap and Secrets.
    async fn remove(&self, m: MemberId) -> Result<(), BackendError> {
        if let Some(object) = self.get(m).await? {
            let grace = u64::from(object.spec.drain_grace_seconds);
            let name = names::object(&m);
            self.cluster
                .delete_compute(&name)
                .await
                .map_err(api_error)?;
            let until = tokio::time::Instant::now() + Duration::from_secs(grace) + END_WAIT;
            while self.get(m).await?.is_some() {
                if tokio::time::Instant::now() >= until {
                    return Err(unavailable(format!(
                        "member {m}: its object is still there"
                    )));
                }
                tokio::time::sleep(POLL).await;
            }
        }
        self.remove_settings(m).await
    }

    /// Writes `suspend`, and the drain grace when one is given.
    async fn suspend(
        &self,
        mut object: KrishivCompute,
        grace_seconds: Option<u32>,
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
    async fn existing(&self, m: MemberId) -> Result<KrishivCompute, BackendError> {
        self.get(m).await?.ok_or(BackendError::NotFound(m))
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
        let m = spec.member_id;
        if self.get(m).await?.is_some() {
            return Ok(reference(m));
        }
        let object = self.object(spec)?;
        if spec.resource_groups.is_some() {
            tracing::warn!(
                backend = "kubernetes",
                org_id = %spec.org_id,
                workspace_id = %spec.workspace_id,
                compute_id = %spec.compute_id,
                "the member starts with no resource groups file; stored limits answer pending and are not enforced on any backend yet"
            );
        }
        match self.write_all(spec, &object).await {
            Ok(()) => Ok(reference(m)),
            Err(e) => {
                // Refused for good: the private key does not stay behind. A retry keeps what it wrote.
                if !e.is_retryable() {
                    // The refusal is the answer; `delete_member` removes what a failed cleanup left.
                    self.remove_settings(m).await.ok();
                }
                Err(e)
            }
        }
    }

    async fn start(&self, r: &BackendRef) -> Result<(), BackendError> {
        let m = member_of(r)?;
        let object = self.existing(m).await?;
        if object.spec.suspend || ended(&object) {
            return Err(invalid("member_ended"));
        }
        Ok(())
    }

    async fn signal_stop(&self, r: &BackendRef) -> Result<(), BackendError> {
        let m = member_of(r)?;
        let object = self.existing(m).await?;
        if ended(&object) {
            return Ok(());
        }
        self.suspend(object, None).await
    }

    async fn stop(&self, r: &BackendRef, grace: Duration) -> Result<(), BackendError> {
        let m = member_of(r)?;
        let object = self.existing(m).await?;
        if ended(&object) {
            return Ok(());
        }
        let seconds = grace.as_secs().clamp(1, MAX_GRACE_SECS);
        // The maximum fits.
        self.suspend(object, Some(u32::try_from(seconds).unwrap_or(u32::MAX)))
            .await?;
        let until = tokio::time::Instant::now() + grace + END_WAIT;
        loop {
            match self.get(m).await? {
                Some(object) if !ended(&object) => {}
                _ => return Ok(()),
            }
            if tokio::time::Instant::now() >= until {
                return Err(unavailable(format!("member {m}: it has not ended")));
            }
            tokio::time::sleep(POLL).await;
        }
    }

    async fn delete(&self, r: &BackendRef) -> Result<(), BackendError> {
        self.remove(member_of(r)?).await
    }

    async fn delete_member(&self, m: &MemberId) -> Result<(), BackendError> {
        match self.remove(*m).await {
            // Another install's object of that name: nothing of ours is held, and its Secrets are not ours.
            Err(BackendError::ForeignRef { .. }) => Ok(()),
            other => other,
        }
    }

    async fn observe(&self, r: &BackendRef) -> Result<Observed, BackendError> {
        let m = member_of(r)?;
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
        let Some(object) = self.get(m).await? else {
            return Ok(seen);
        };
        if object.status.is_none() {
            seen.state = ObservedState::Created;
            return Ok(seen);
        }
        let Some(status) = current_status(&object) else {
            seen.state = ObservedState::Starting;
            return Ok(seen);
        };
        seen.ready_at = status.ready_at.as_ref().map(|t| t.0);
        match phase(status) {
            Phase::Exited | Phase::Refused => {
                seen.state = ObservedState::Exited {
                    code: status.exit_code,
                };
                seen.finished_at = status.finished_at.as_ref().map(|t| t.0).or_else(|| {
                    // A refusal ends no process: the time of the refusing condition.
                    status
                        .conditions
                        .iter()
                        .map(|c| c.last_transition_time.0)
                        .max()
                });
            }
            Phase::Running => {
                let host = format!("{}.{}.svc", names::object(&m), self.config.namespace);
                seen.address = Some(format!("{host}:{CONNECT_PORT}"));
                match self.probe.probe(&format!("{host}:{ADMIN_PORT}"), m).await {
                    Some(identity) => {
                        seen.state = ObservedState::Running;
                        seen.reported_member = identity.member;
                    }
                    None => seen.state = ObservedState::Starting,
                }
            }
            Phase::Pending | Phase::Queued | Phase::Starting | Phase::Unknown => {
                seen.state = ObservedState::Starting;
            }
        }
        Ok(seen)
    }

    async fn list(&self, owner: &InstallId) -> Result<Vec<(MemberId, BackendRef)>, BackendError> {
        let found = self
            .cluster
            .computes(&owner.0.to_string())
            .await
            .map_err(api_error)?;
        Ok(found
            .into_iter()
            .filter_map(|object| {
                let label = object.metadata.labels.as_ref()?.get(MEMBER_LABEL)?;
                let m = MemberId(Uuid::parse_str(label).ok()?);
                Some((m, reference(m)))
            })
            .collect())
    }

    async fn update_trust(&self, r: &BackendRef, t: &TrustMaterial) -> Result<(), BackendError> {
        let m = member_of(r)?;
        let labels = self.existing(m).await?.metadata.labels.unwrap_or_default();
        self.cluster
            .apply_secret(&names::trust_material(&m), &labels, trust_data(t))
            .await
            .map_err(api_error)?;
        self.cluster
            .apply_secret(
                &names::member_token(&m),
                &labels,
                token_data(t.member_token.expose()),
            )
            .await
            .map_err(api_error)
    }

    async fn renew_token(&self, r: &BackendRef, token: &MemberToken) -> Result<(), BackendError> {
        let m = member_of(r)?;
        let labels = self.existing(m).await?.metadata.labels.unwrap_or_default();
        self.cluster
            .apply_secret(
                &names::member_token(&m),
                &labels,
                token_data(token.expose()),
            )
            .await
            .map_err(api_error)
    }
}
