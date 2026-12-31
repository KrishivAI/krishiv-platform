// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The backend interface: what turns a member row into a running server.
//!
//! A backend never writes Postgres: it returns [`Observed`] and the compute manager writes the state. Every call
//! is idempotent on the member id, and the reconcile loop retries a call that failed with a
//! [retryable](BackendError::is_retryable) error. The futures are `Send`, so the loop can run them on any worker.

use std::fmt;
use std::future::Future;
use std::time::Duration;

use jiff::Timestamp;
use serde_json::{Map, Value};
use uuid::Uuid;

/// What the backend reported for a member's object.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ObjectSeen {
    /// `list` did not return it.
    NotListed,
    /// Listed, but `observe` found it dead.
    Dead,
    /// Alive, and its identity report names this member (engine need CM-E1).
    AliveAsThisMember,
    /// Alive, but its identity report names another member or none: not ours to adopt.
    AliveAsAnother,
}

/// A member's id (`compute_members.id`): the key every backend call is idempotent on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct MemberId(pub Uuid);

impl fmt::Display for MemberId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

/// The install's id: `list` returns the objects this install holds and no other install's.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct InstallId(pub Uuid);

/// The size a member runs at, resolved from the size list before the backend sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemberSize {
    /// The size's name (`compute_members.size`).
    pub name: String,
    /// CPU in thousandths of a core.
    pub cpu_millis: u32,
    /// Memory in bytes: `local`'s `memory.max`, the pod's request and limit.
    pub memory_bytes: u64,
}

/// Where the exact engine version comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EngineArtifact {
    /// A container image by digest (`docker`, `kubernetes`).
    Image(String),
    /// An engine binary on this machine (`local`).
    Binary(std::path::PathBuf),
}

/// A member's compute-internal token: what it presents on the compute-internal listener, as the signer made it.
/// The manager writes it as a file at start and a fresh one at half its life; the holder reads the file again and
/// never asks for one. Never printed: see the `Debug` impl.
#[derive(Clone, PartialEq, Eq)]
pub struct MemberToken(String);

impl MemberToken {
    /// The token as the signer made it.
    #[must_use]
    pub fn new(token: String) -> Self {
        Self(token)
    }

    /// The token itself, for the file it is written to.
    #[must_use]
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for MemberToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("MemberToken(<redacted>)")
    }
}

/// The material a member verifies callers with and serves TLS with, and its own token. Renewed in place by
/// [`ComputeBackend::update_trust`], never only at `create`. Never a long-lived storage credential (S1 rule 4).
#[derive(Clone, PartialEq, Eq)]
pub struct TrustMaterial {
    /// The platform's verification keys (JWKS document).
    pub verification_keys: String,
    /// The member's certificate chain, PEM.
    pub certificate_pem: String,
    /// The member's private key, PEM. Never printed: see the `Debug` impl.
    pub private_key_pem: String,
    /// The certificates the member takes client certificates under (`krishiv.auth.clientCa`), PEM: for a member of
    /// an installed compute, `platformd`'s program issuing certificate only, never the install root (HQ1-2,
    /// CS13 (2)). Empty when the member is given no client trust anchor. The backend writes it beside the
    /// certificate and puts its path where an engine setting's value holds [`CLIENT_CA_PATH`].
    pub client_ca_pem: String,
    /// The member's compute-internal token. Renewed far more often than the rest, by
    /// [`ComputeBackend::renew_token`].
    pub member_token: MemberToken,
}

impl fmt::Debug for TrustMaterial {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TrustMaterial")
            .field("verification_keys", &self.verification_keys.len())
            .field("certificate_pem", &self.certificate_pem.len())
            .field("private_key_pem", &"<redacted>")
            .field("client_ca_pem", &self.client_ca_pem.len())
            .field("member_token", &self.member_token)
            .finish()
    }
}

impl TrustMaterial {
    /// This material's version: [`trust_version`] of its verification keys, certificate and client trust anchor.
    #[must_use]
    pub fn version(&self) -> String {
        trust_version(
            &self.verification_keys,
            &self.certificate_pem,
            &self.client_ca_pem,
        )
    }
}

/// The stand-in, in an engine setting's value ([`MemberSpec::engine_config`]), for the path of the member's
/// [`TrustMaterial::client_ca_pem`] file, which only the backend knows. Equal to
/// `krishiv_platform_identity::authority::CLIENT_CA_PATH` (checked where `platformd` builds the settings).
pub const CLIENT_CA_PATH: &str = "<client-ca>";

/// The stand-in, in an engine setting's value ([`MemberSpec::engine_config`]), for the path of the member's
/// compute-internal token file ([`TrustMaterial::member_token`]), which only the backend knows. The backend
/// rewrites that file on [`ComputeBackend::renew_token`], so a setting naming it (an Iceberg REST catalog's
/// `token = file:<member-token>`) reads the renewed token.
pub const MEMBER_TOKEN_PATH: &str = "<member-token>";

/// The stand-in, in an engine setting's value ([`MemberSpec::engine_config`]), for the base URL a member reaches
/// `platformd`'s compute-internal listener at (`http://<host>:<port>`, no trailing `/`), which only the backend
/// knows: on `local` the listener's own address, on `docker` the address the container reaches the host at. A
/// declared catalog's `uri` is `<compute-internal-url>/internal/compute/v1/iceberg` (J6-E4).
pub const COMPUTE_INTERNAL_URL: &str = "<compute-internal-url>";

/// How long a draining member's running queries may take before the engine cancels them.
const DRAIN_TIME: Duration = Duration::from_mins(5);

/// What the engine needs after its own drain time: up to 10 s for the cancelled queries to stop and 5 s to close.
const DRAIN_MARGIN: Duration = Duration::from_secs(15);

/// How long after the graceful stop a draining member is killed, the reconcile loop's grace: the queries' whole
/// time and then what the engine needs to end by itself.
pub const DRAIN_GRACE: Duration = DRAIN_TIME.saturating_add(DRAIN_MARGIN);

/// The engine setting of how long running queries may finish after the graceful stop (30 s when it is not set).
/// A backend that signals the engine itself sets it with [`drain_setting`]; the member's spec cannot.
pub const DRAIN_KEY: &str = "krishiv.server.shutdownTimeout";

/// [`DRAIN_KEY`] as `<key>=<value>`: the queries' whole time, which ends before the kill ([`DRAIN_GRACE`]) by what
/// the engine needs to end by itself.
#[must_use]
pub fn drain_setting() -> String {
    format!("{DRAIN_KEY}={}s", DRAIN_TIME.as_secs())
}

/// Refuses a spec whose engine setting names [`COMPUTE_INTERNAL_URL`] while the backend was given no address for
/// the compute-internal listener (`url` is `None`): the engine would call a host named `<compute-internal-url>`.
///
/// # Errors
///
/// [`BackendError::Invalid`] naming the setting.
pub fn check_compute_internal(spec: &MemberSpec, url: Option<&str>) -> Result<(), BackendError> {
    if url.is_some() {
        return Ok(());
    }
    match spec
        .engine_config
        .iter()
        .find(|(_, value)| value.contains(COMPUTE_INTERNAL_URL))
    {
        Some((key, _)) => Err(BackendError::Invalid {
            reason: format!(
                "engine setting {key} names {COMPUTE_INTERNAL_URL}, but this backend has no compute-internal address"
            ),
        }),
        None => Ok(()),
    }
}

/// Refuses a spec whose engine setting names [`CLIENT_CA_PATH`] while its [`TrustMaterial::client_ca_pem`] is
/// empty: the setting would point the engine at an empty file, so the backend says why before the engine does.
///
/// # Errors
///
/// [`BackendError::Invalid`] naming the setting.
pub fn check_client_ca(spec: &MemberSpec) -> Result<(), BackendError> {
    if !spec.trust.client_ca_pem.is_empty() {
        return Ok(());
    }
    match spec
        .engine_config
        .iter()
        .find(|(_, value)| value.contains(CLIENT_CA_PATH))
    {
        Some((key, _)) => Err(BackendError::Invalid {
            reason: format!(
                "engine setting {key} names {CLIENT_CA_PATH}, but the member has no client trust anchor"
            ),
        }),
        None => Ok(()),
    }
}

/// The version of trust material with these verification keys, this certificate and this client trust anchor: `sha256:` and the lowercase hex SHA-256 of the
/// three, each preceded by its length in bytes, so moving text from one into another changes the version. An empty client trust anchor adds nothing, so a member
/// given none keeps the version it was stored with before the anchor existed. The compute manager stores it per member and compares it with the current one to
/// know when to call [`ComputeBackend::update_trust`]. Never over the private key, which changes only with its certificate, nor over the token, which is renewed
/// on its own.
#[must_use]
pub fn trust_version(
    verification_keys: &str,
    certificate_pem: &str,
    client_ca_pem: &str,
) -> String {
    use sha2::{Digest, Sha256};
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut hash = Sha256::new();
    let anchor = (!client_ca_pem.is_empty()).then_some(client_ca_pem);
    for part in [verification_keys, certificate_pem]
        .into_iter()
        .chain(anchor)
    {
        hash.update((part.len() as u64).to_be_bytes());
        hash.update(part.as_bytes());
    }
    let mut out = String::with_capacity(7 + 64);
    out.push_str("sha256:");
    for b in hash.finalize() {
        out.push(char::from(HEX[usize::from(b >> 4)]));
        out.push(char::from(HEX[usize::from(b & 0x0f)]));
    }
    out
}

/// Everything a backend needs to create one member.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemberSpec {
    /// The member, the idempotency key.
    pub member_id: MemberId,
    /// Its organization, workspace and compute, for the backend's labels.
    pub org_id: Uuid,
    /// See `org_id`.
    pub workspace_id: Uuid,
    /// See `org_id`.
    pub compute_id: Uuid,
    /// The principal that owns the compute, for the backend's labels: an id, never a name or an address.
    pub owner_id: Uuid,
    /// The size, resolved.
    pub size: MemberSize,
    /// The exact engine version, resolved at start (`compute_members.engine_version`).
    pub engine_version: String,
    /// The image or binary of that version.
    pub engine: EngineArtifact,
    /// The Spark version the compute speaks (`computes.spark_version`).
    pub spark_version: String,
    /// The engine configuration the platform writes: limits, resource groups, locked settings. Sorted by key.
    pub engine_config: Vec<(String, String)>,
    /// The resource-group document the member starts with. The backend gives the member a file of its
    /// own with it, which the engine can replace, and sets the engine's setting to that file. It is the first value
    /// only: the running engine's document is what the compute's pass compares. On `kubernetes` the file is read-only
    /// and stays the start value: the pass replaces no document there. `None`: the engine has no groups.
    pub resource_groups: Option<String>,
    /// The Python environment, when the compute has one.
    pub environment_ref: Option<String>,
    /// The trust material.
    pub trust: TrustMaterial,
    /// The operating-system user the member runs as (`compute_members.local_uid`, `compute.local_users`):
    /// set by the compute manager from the member row, `None` without a range. Only the `local` backend
    /// takes one; the others refuse it as [`BackendError::Invalid`].
    pub run_as: Option<u32>,
}

/// The backend's handle of a member's object (`compute_members.backend_ref`, a JSON object): pid, start time and
/// port for `local`, a container id, an object name. Only the backend that made it reads its fields.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackendRef(Map<String, Value>);

impl BackendRef {
    /// A reference from its stored object.
    #[must_use]
    pub fn from_object(fields: Map<String, Value>) -> Self {
        Self(fields)
    }

    /// The stored object.
    #[must_use]
    pub fn as_object(&self) -> &Map<String, Value> {
        &self.0
    }

    /// One field.
    #[must_use]
    pub fn get(&self, key: &str) -> Option<&Value> {
        self.0.get(key)
    }
}

/// The process state a backend sees.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ObservedState {
    /// The backend holds no object for the reference.
    Absent,
    /// Created, not started.
    Created,
    /// Started, not yet ready.
    Starting,
    /// Alive and ready.
    Running,
    /// The process ended.
    Exited {
        /// Its exit code, when the backend has one.
        code: Option<i32>,
    },
}

impl ObservedState {
    /// Whether the process is alive.
    #[must_use]
    pub fn is_alive(self) -> bool {
        matches!(self, Self::Starting | Self::Running)
    }
}

/// The addresses a client outside the cell reaches the member at (`compute_members.client_endpoints`), each
/// `host:port`; never the internal `address`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ClientEndpoints {
    /// Spark Connect.
    pub spark_connect: Option<String>,
    /// Arrow Flight SQL.
    pub flight_sql: Option<String>,
}

/// What `observe` saw. Times are the backend's own where it has them; section 9 says which closes an
/// interval.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Observed {
    /// The process state.
    pub state: ObservedState,
    /// The internal address (`host:port`), when alive.
    pub address: Option<String>,
    /// The client addresses.
    pub client_endpoints: ClientEndpoints,
    /// When the member became ready (K8s `Ready` `lastTransitionTime`).
    pub ready_at: Option<Timestamp>,
    /// When the process ended (pidfd, Docker `State.FinishedAt`, K8s `terminated.finishedAt`).
    pub finished_at: Option<Timestamp>,
    /// The member id the engine's identity report names (engine need CM-E1), when it answered.
    pub reported_member: Option<MemberId>,
    /// The member's log writer went away before its pipes closed (`sandboxes.md`, "A writer gone before its
    /// pipes close"): the member ended by that loss, outside the crash count. Only a backend that runs a writer
    /// beside the member (`local`) sets it.
    pub writer_lost: Option<WriterLost>,
    /// The last lines a member wrote before it ended without ever being ready: why its start failed. Only for such
    /// a member (no customer code ran in it), and only from a backend that reads them (`local`).
    pub last_output: Option<String>,
}

/// A member's log writer gone before its pipes closed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct WriterLost {
    /// The writer's exit status, only when this `platformd` started the writer and reaped it.
    pub exit_status: Option<i32>,
}

impl Observed {
    /// What adoption reads from this observation of a listed object of member `expected`.
    #[must_use]
    pub fn seen_as(&self, expected: MemberId) -> ObjectSeen {
        if !self.state.is_alive() {
            ObjectSeen::Dead
        } else if self.reported_member == Some(expected) {
            ObjectSeen::AliveAsThisMember
        } else {
            ObjectSeen::AliveAsAnother
        }
    }
}

/// What a backend can do.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "one flag per capability of the spec's list"
)]
pub struct BackendCaps {
    /// It starts and stops members (a `registered` compute has no members and is not a backend of this trait:
    /// `krishiv_platform_computes::registered`).
    pub start_stop: bool,
    /// It resizes a member in place.
    pub resize_in_place: bool,
    /// It queues a member until capacity frees (Kueue).
    pub queueing: bool,
    /// It ships member logs.
    pub logs: bool,
    /// It claims from a warm pool (cloud only).
    pub claim: bool,
    /// Its members outlive `platformd`.
    pub survives_platformd_restart: bool,
    /// Size limits are enforced (`local` without a delegated cgroup: no, and the page says so).
    pub limits_enforced: bool,
    /// Program routes are separated from customer code: a member's code (Python UDFs) cannot read `platformd`'s
    /// files, keys and environment or another member's. `local` without `compute.local_users`: no, and
    /// accepted only on a single-person install (the compute manager's rule).
    pub separates_customer_code: bool,
}

/// A backend call that failed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum BackendError {
    /// The spec cannot run here (size too large, image or binary missing): retrying does not help.
    #[error("the member cannot run on this backend: {reason}")]
    Invalid {
        /// Why, for `state_reason` and the event.
        reason: String,
    },
    /// The backend holds no object for the reference.
    #[error("the backend holds no object for member {0}")]
    NotFound(MemberId),
    /// The backend does not do this (`start` on one without start and stop).
    #[error("the {backend} backend does not support {operation}")]
    NotSupported {
        /// The backend's kind.
        backend: &'static str,
        /// The call.
        operation: &'static str,
    },
    /// The reference is not one this backend made, or names another process (`local`: the start time differs).
    #[error("the reference is not this backend's object: {reason}")]
    ForeignRef {
        /// Why.
        reason: String,
    },
    /// The backend or its API is not available now: the reconcile loop retries with backoff.
    #[error("the backend is unavailable: {reason}")]
    Unavailable {
        /// Why.
        reason: String,
    },
}

impl BackendError {
    /// Whether the reconcile loop retries the call.
    #[must_use]
    pub fn is_retryable(&self) -> bool {
        matches!(self, Self::Unavailable { .. })
    }

    /// The failure as one word of a closed list, for a metric's label.
    #[must_use]
    pub const fn class(&self) -> &'static str {
        match self {
            Self::Invalid { .. } => "invalid",
            Self::NotFound(_) => "not_found",
            Self::NotSupported { .. } => "not_supported",
            Self::ForeignRef { .. } => "foreign_ref",
            Self::Unavailable { .. } => "unavailable",
        }
    }
}

/// A compute backend. Entitlement checks sit above it.
pub trait ComputeBackend: Send + Sync {
    /// The backend's kind (`computes.backend`).
    fn kind(&self) -> &'static str;

    /// What it can do.
    fn capabilities(&self) -> BackendCaps;

    /// Whether the spec can run here: the size fits, the image or binary is present.
    fn validate(&self, spec: &MemberSpec) -> impl Future<Output = Result<(), BackendError>> + Send;

    /// Make the member's object; a second call for the same member returns the same reference, unless the
    /// object was made with another [`run_as`](MemberSpec::run_as): that call is `Invalid` and leaves the object.
    fn create(
        &self,
        spec: &MemberSpec,
    ) -> impl Future<Output = Result<BackendRef, BackendError>> + Send;

    /// Start the object.
    fn start(&self, r: &BackendRef) -> impl Future<Output = Result<(), BackendError>> + Send;

    /// Deliver the graceful stop, the engine's drain (E20: `SIGTERM` on `local`), and answer once it is delivered,
    /// without waiting for the process to end. `Ok` means the signal reached the object (or nothing runs): the
    /// reconcile pass then never sends it again, observes the drain, and kills with `stop(r, 0)` at the grace's
    /// end. A retryable error means nothing was delivered. Its await is bounded by the backend's own call time,
    /// never by a grace.
    fn signal_stop(&self, r: &BackendRef) -> impl Future<Output = Result<(), BackendError>> + Send;

    /// Stop the object, after the engine's drain, waiting at most `grace` before it is killed. `Ok` means the
    /// member **has ended** (or nothing ran): the first `observe` after it sees no live process. The reconcile pass
    /// reads an `Ok` kill (`stop(r, 0)`) as "due now" and writes the end on its next observation, so a backend whose
    /// kill only asks for the end (a pod delete) must wait for it here, or answer `Unavailable`. The conformance
    /// suite checks this.
    fn stop(
        &self,
        r: &BackendRef,
        grace: Duration,
    ) -> impl Future<Output = Result<(), BackendError>> + Send;

    /// Remove the object; removing an absent object succeeds.
    fn delete(&self, r: &BackendRef) -> impl Future<Output = Result<(), BackendError>> + Send;

    /// Remove whatever the backend holds for the member id when no reference to it is stored: a `create` that
    /// failed part way (a half object), or one whose answer was lost. It ends what runs of it, as `delete` does;
    /// removing nothing succeeds. The reconcile pass frees a member's `compute.local_users` user only after this
    /// answered `Ok`.
    fn delete_member(&self, m: &MemberId) -> impl Future<Output = Result<(), BackendError>> + Send;

    /// What the backend sees of the object.
    fn observe(
        &self,
        r: &BackendRef,
    ) -> impl Future<Output = Result<Observed, BackendError>> + Send;

    /// Every object this backend holds for the install, for the orphan sweep and adoption.
    fn list(
        &self,
        owner: &InstallId,
    ) -> impl Future<Output = Result<Vec<(MemberId, BackendRef)>, BackendError>> + Send;

    /// Renew the trust material of a member in place; idempotent.
    fn update_trust(
        &self,
        r: &BackendRef,
        t: &TrustMaterial,
    ) -> impl Future<Output = Result<(), BackendError>> + Send;

    /// Replace the member's token file with a fresh token; idempotent. The member reads the file again, so
    /// nothing is signalled and nothing else of its trust material is written.
    fn renew_token(
        &self,
        r: &BackendRef,
        token: &MemberToken,
    ) -> impl Future<Output = Result<(), BackendError>> + Send;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn observed(state: ObservedState, reported: Option<MemberId>) -> Observed {
        Observed {
            state,
            address: None,
            client_endpoints: ClientEndpoints::default(),
            ready_at: None,
            finished_at: None,
            reported_member: reported,
            writer_lost: None,
            last_output: None,
        }
    }

    fn material(keys: &str, cert: &str, private_key: &str, token: &str) -> TrustMaterial {
        TrustMaterial {
            verification_keys: keys.to_owned(),
            certificate_pem: cert.to_owned(),
            private_key_pem: private_key.to_owned(),
            client_ca_pem: String::new(),
            member_token: MemberToken::new(token.to_owned()),
        }
    }

    #[test]
    fn the_queries_have_five_minutes_and_the_kill_comes_after_the_engines_own_end() {
        assert_eq!(drain_setting(), "krishiv.server.shutdownTimeout=300s");
        assert_eq!(DRAIN_GRACE, Duration::from_secs(315));
    }

    #[test]
    fn the_trust_version_covers_the_keys_the_certificate_and_the_client_anchor_only() {
        let base = material(r#"{"keys":[]}"#, "CERT", "KEY", "t1");
        // Pinned: the stored versions of running members must not change with a refactor.
        assert_eq!(
            base.version(),
            "sha256:654a1715bedf37c7a02bfccb46def78c9345d0450b29a41f0edfe5a667c363bb"
        );
        assert_eq!(base.version(), trust_version(r#"{"keys":[]}"#, "CERT", ""));
        assert_eq!(
            material(r#"{"keys":[]}"#, "CERT", "KEY2", "t2").version(),
            base.version()
        );
        assert_ne!(
            material(r#"{"keys":[1]}"#, "CERT", "KEY", "t1").version(),
            base.version()
        );
        assert_ne!(
            material(r#"{"keys":[]}"#, "CERT2", "KEY", "t1").version(),
            base.version()
        );
        assert_ne!(trust_version("ab", "c", ""), trust_version("a", "bc", ""));
        // The client anchor counts once set, and text moved into it from the certificate changes the version.
        let anchored = TrustMaterial {
            client_ca_pem: "CA".to_owned(),
            ..base.clone()
        };
        assert_ne!(anchored.version(), base.version());
        assert_eq!(
            anchored.version(),
            trust_version(r#"{"keys":[]}"#, "CERT", "CA")
        );
        assert_ne!(
            trust_version("k", "CERTCA", ""),
            trust_version("k", "CERT", "CA")
        );
        assert_ne!(
            trust_version("k", "CERT", "C"),
            trust_version("k", "CER", "TC")
        );
    }

    #[test]
    fn adoption_reads_liveness_and_the_identity_report() {
        let me = MemberId(Uuid::from_u128(1));
        let other = MemberId(Uuid::from_u128(2));
        assert_eq!(
            observed(ObservedState::Running, Some(me)).seen_as(me),
            ObjectSeen::AliveAsThisMember
        );
        assert_eq!(
            observed(ObservedState::Starting, Some(me)).seen_as(me),
            ObjectSeen::AliveAsThisMember
        );
        assert_eq!(
            observed(ObservedState::Running, Some(other)).seen_as(me),
            ObjectSeen::AliveAsAnother
        );
        assert_eq!(
            observed(ObservedState::Running, None).seen_as(me),
            ObjectSeen::AliveAsAnother
        );
        assert_eq!(
            observed(ObservedState::Exited { code: Some(0) }, Some(me)).seen_as(me),
            ObjectSeen::Dead
        );
        assert_eq!(
            observed(ObservedState::Created, Some(me)).seen_as(me),
            ObjectSeen::Dead
        );
        assert_eq!(
            observed(ObservedState::Absent, None).seen_as(me),
            ObjectSeen::Dead
        );
    }

    #[test]
    fn only_unavailable_is_retried() {
        let id = MemberId(Uuid::from_u128(1));
        assert!(BackendError::Unavailable { reason: "x".into() }.is_retryable());
        for e in [
            BackendError::Invalid { reason: "x".into() },
            BackendError::NotFound(id),
            BackendError::NotSupported {
                backend: "fixed",
                operation: "start",
            },
            BackendError::ForeignRef { reason: "x".into() },
        ] {
            assert!(!e.is_retryable(), "{e}");
        }
    }

    #[test]
    fn trust_material_never_prints_the_key_or_the_token() {
        let t = TrustMaterial {
            verification_keys: "{}".into(),
            certificate_pem: "CERT".into(),
            private_key_pem: "-----BEGIN PRIVATE KEY-----secret".into(),
            client_ca_pem: "CA".into(),
            member_token: MemberToken::new("header.hidden.signature".into()),
        };
        let shown = format!("{t:?}");
        assert!(!shown.contains("secret"), "{shown}");
        assert!(!shown.contains("hidden"), "{shown}");
        assert!(shown.contains("<redacted>"), "{shown}");
    }

    #[test]
    fn a_reference_keeps_its_object() {
        let mut m = Map::new();
        m.insert("pid".into(), Value::from(42));
        let r = BackendRef::from_object(m.clone());
        assert_eq!(r.as_object(), &m);
        assert_eq!(r.get("pid"), Some(&Value::from(42)));
        assert_eq!(r.get("port"), None);
    }
}
