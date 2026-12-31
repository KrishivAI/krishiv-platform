// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `serve`'s compute manager loop (J6-A2, KB-1): with [`LOCAL_ENGINE`] or [`KUBERNETES_NAMESPACE`] set, `serve`
//! (or [`KUBERNETES_NAMESPACE_PREFIX`]), or a backend the binary links ([`crate::ext::PluggedComputes`]), it
//! runs one [`Executor`] beside its listeners, so a compute asked to start gets a member, given the spec of
//! [`PlatformSpecs`]: a `krishiv server` child of `platformd` ([`LocalBackend`]), or a `KrishivCluster` object the
//! engine's operator runs ([`KubernetesBackend`]), either checked ready by the admin probe ([`AdminProbe`]). Without either
//! `serve` runs no loop (logged once): a compute asked to start stays `starting`. A `kubernetes` member declares no
//! catalogs and has no client address yet.
//!
//! The loop needs the install authority ([`crate::serve::AUTHORITY_DIR`]; a configured engine without it is a
//! configuration error) and an install: it waits for the program certificate, so a `serve` started before `init`
//! begins after it, polling every [`WAIT_INSTALL`]. Then, once per process: the `platform` signer is read or
//! made in the authority directory and its public keys put in `signing_keys` (`signer_keys`, which retires every key
//! of another signer); the backend is opened off the runtime (its start sweep blocks); the executor serves until the
//! shutdown's first stage, as the housekeeping loop does. A failure of any of these is logged and the whole start
//! tried again. Beside the executor the signer's key is replaced on its schedule; a failure there is logged and tried
//! again, and the loop goes on with the key it has.
//!
//! Also beside it runs the orphan sweep ([`Sweeper`]): what the backend still holds for members that are over, or
//! that no row knows, is removed, at the start and every five minutes.
//!
//! With an engine that takes the catalog settings ([`LOCAL_ENGINE_CATALOGS`]), the compute-internal listener and
//! the managed storage root ([`crate::managed::STORAGE_ROOT`]), a member declares its workspace's live catalogs ([`PlatformSpecs::with_catalogs`], `catalog_wiring`): the
//! Iceberg root it reaches the listener at and its workspace's folder. Without any of the three it declares none
//! (logged once), and a statement on it sees no workspace catalog. With [`LOCAL_ENGINE_STATEMENTS`] too, a new
//! member reaches those catalogs as each statement's owner (design C-6): it exchanges the statement assertion at the
//! listener's statement token route rather than reading a member token.
//!
//! *Readings mine:* `compute.local_users` is not configured here yet (members run as `platformd`'s user, the
//! compose form); the install's size list is the open edition's default, as the compute routes'.

use std::collections::BTreeMap;
use std::future::Future;
use std::net::IpAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use jiff::Timestamp;
use krishiv_platform_compute_kubernetes::backend::{
    self as kubernetes, KubernetesBackend, KubernetesConfig,
};
use krishiv_platform_compute_kubernetes::cluster::KubeApi;
use krishiv_platform_compute_kubernetes::placement::{NamespacePrefix, Placement};
use krishiv_platform_computes::admission::Admission;
use krishiv_platform_computes::backend::{
    AnyBackend, ComputeBackend, EngineArtifact, InstallId, MemberId,
};
use krishiv_platform_computes::engine::{EngineCatalog, Version};
use krishiv_platform_computes::local::{AdminProbe, LocalBackend, LocalConfig, ReadyProbe};
use krishiv_platform_computes::orphans::{SweepError, Sweeper, Swept};
use krishiv_platform_computes::pass::Executor;
use krishiv_platform_computes::reconcile::Policy;
use krishiv_platform_computes::sizes::SizeList;
use krishiv_platform_computes::start_queue;
use krishiv_platform_identity::authority::ListenerNames;
use krishiv_platform_identity::compute_token::SignerSlot;
use krishiv_platform_identity::signer::Signer;
use krishiv_platform_identity::verifier::PlatformKeys;
use krishiv_platform_records::serve::IngestService;
use krishiv_platform_store::{Store, StoreError};
use krishiv_platform_telemetry::metrics::Metrics;
use uuid::Uuid;

use crate::admin_trust::{RecordedTrust, warn_old_members};
use crate::compute_internal::ICEBERG_ROOT;
use crate::compute_specs::{CatalogWiring, MemberCredentials, MemberEngine, PlatformSpecs};
use crate::event_collectors::EventCollectors;
use crate::ext::{OpenComputes, PluggedComputes, Reachable};
use crate::install_authority::{InstallAuthority, ProgramCertificates};
use crate::log_text::{error_text, log_error};
use crate::serve::{LISTEN_COMPUTE_INTERNAL, ServeError, log};
use crate::signer_keys::{Missing, SignerKeys};

/// The engine binary `local` members run; set, `serve` runs the compute loop.
pub const LOCAL_ENGINE: &str = "KRISHIV_COMPUTES_LOCAL_ENGINE";
/// That binary's exact version (required with it).
pub const LOCAL_ENGINE_VERSION: &str = "KRISHIV_COMPUTES_LOCAL_ENGINE_VERSION";
/// `true` when the binary takes `krishiv.server.memberId` (engine need CM-E1), `false` for an older one (its members
/// are started below the identity floor). Required with the engine, no default: a wrong guess either way fails every
/// start (an older engine refuses the key; a CM-E1 engine without it answers an empty member id).
pub const LOCAL_ENGINE_MEMBER_ID: &str = "KRISHIV_COMPUTES_LOCAL_ENGINE_MEMBER_ID";
/// `true` when the binary takes the catalog settings (a `token` file read per request and `option.actAsUser`,
/// engine PR #1239), so members declare their workspace's catalogs; `false` or unset for an older one, which
/// refuses those keys at start: its members declare no catalog. Unlike [`LOCAL_ENGINE_MEMBER_ID`] it has a
/// default, since `false` on a newer engine only leaves the catalogs out.
pub const LOCAL_ENGINE_CATALOGS: &str = "KRISHIV_COMPUTES_LOCAL_ENGINE_CATALOGS";
/// `true` when the binary asks `platformd` before it opens a session (engine need MCP-E3, both of its PRs: the
/// `krishiv.platform.accessCheck.*` and the `krishiv.auth.program.*` settings), so every new session of a member is
/// checked for `RUN`; `false` or unset for an older one, which refuses those keys at start: its members do not ask.
/// `true` needs [`LOCAL_ENGINE`] (members of the `kubernetes` backend cannot ask yet) and the compute-internal
/// listener ([`crate::serve::LISTEN_COMPUTE_INTERNAL`]); without either the start is refused, so a check that was
/// asked for is never left out. A member reads its settings when it starts, so a change
/// reaches the members started from then on; one that is already running keeps what it started with.
pub const LOCAL_ENGINE_ACCESS_CHECK: &str = "KRISHIV_COMPUTES_LOCAL_ENGINE_ACCESS_CHECK";
/// `true` when the binary is built with `oidc` and takes the signed-assertion and delegated catalog settings
/// (design C-6), so a new member with catalogs runs its statements as their owner: it checks the statement assertion
/// against the compute-internal listener's statement keys and exchanges it there for a per-catalog token; its
/// catalogs read no member token. `false` or unset: new members take the member-token path. A member keeps the path it was
/// started with. A job's SQL task sends no signed assertion yet, so its catalog calls are refused on a member with
/// this path: leave it off where jobs read or write workspace catalogs. Only read with [`LOCAL_ENGINE_CATALOGS`]
/// `true`.
pub const LOCAL_ENGINE_STATEMENTS: &str = "KRISHIV_COMPUTES_LOCAL_ENGINE_STATEMENTS";
/// `true` when the binary takes `krishiv.pipeline.managedStorageRoot` (0.4.0 or later), so a new member lets a caller
/// check a pipeline whose state is in the workspace's own folder. `false` or unset for an older one, which refuses the
/// setting at start: a check then answers that the caller may not use the folder. Only read with
/// [`LOCAL_ENGINE_CATALOGS`] `true`.
pub const LOCAL_ENGINE_PIPELINES: &str = "KRISHIV_COMPUTES_LOCAL_ENGINE_PIPELINES";
/// The members' directories (`<data dir>/computes`; required with the engine).
pub const LOCAL_ROOT: &str = "KRISHIV_COMPUTES_LOCAL_ROOT";
/// The ports members take, `first-last`, two each (required with the engine).
pub const LOCAL_PORTS: &str = "KRISHIV_COMPUTES_LOCAL_PORTS";
/// The address members bind; default `127.0.0.1`.
pub const LOCAL_HOST: &str = "KRISHIV_COMPUTES_LOCAL_HOST";
/// The host name clients reach members at; default `localhost`. `none`: clients cannot reach them, and no address is
/// given (the compose form).
pub const LOCAL_ADVERTISED_HOST: &str = "KRISHIV_COMPUTES_LOCAL_ADVERTISED_HOST";
/// The cgroup v2 directory delegated to `platformd`; unset: the form without one (limits not enforced).
pub const LOCAL_CGROUP: &str = "KRISHIV_COMPUTES_LOCAL_CGROUP";
/// The `krishiv-logwriter` binary; unset: members' output goes to files in their directory.
pub const LOCAL_LOG_WRITER: &str = "KRISHIV_COMPUTES_LOCAL_LOG_WRITER";

/// The one namespace `kubernetes` members run in; set, `serve` runs the compute loop over the cluster it is in.
pub const KUBERNETES_NAMESPACE: &str = "KRISHIV_COMPUTES_KUBERNETES_NAMESPACE";
/// Instead of [`KUBERNETES_NAMESPACE`]: what the names of the organizations' namespaces start with. Each organization's
/// members then run in a namespace and on nodes of their own ([`Placement::PerOrganization`]). Changing from one to the
/// other needs every compute stopped first: a member of the other form is not found again.
pub const KUBERNETES_NAMESPACE_PREFIX: &str = "KRISHIV_COMPUTES_KUBERNETES_NAMESPACE_PREFIX";
/// The `RuntimeClass` of members' pods, for example a sandboxed one; unset: the cluster's default.
pub const KUBERNETES_RUNTIME_CLASS: &str = "KRISHIV_COMPUTES_KUBERNETES_RUNTIME_CLASS";
/// The engine image members run, pinned by digest (required with the namespace).
pub const KUBERNETES_IMAGE: &str = "KRISHIV_COMPUTES_KUBERNETES_IMAGE";
/// That image's exact engine version (required with the namespace).
pub const KUBERNETES_ENGINE_VERSION: &str = "KRISHIV_COMPUTES_KUBERNETES_ENGINE_VERSION";
/// As [`LOCAL_ENGINE_MEMBER_ID`], for the image (required with the namespace).
pub const KUBERNETES_ENGINE_MEMBER_ID: &str = "KRISHIV_COMPUTES_KUBERNETES_ENGINE_MEMBER_ID";
/// The ephemeral storage of a member in bytes; default [`DEFAULT_EPHEMERAL_BYTES`].
pub const KUBERNETES_EPHEMERAL_BYTES: &str = "KRISHIV_COMPUTES_KUBERNETES_EPHEMERAL_BYTES";
/// The Kueue local queue members wait in; unset: no queue.
pub const KUBERNETES_QUEUE: &str = "KRISHIV_COMPUTES_KUBERNETES_QUEUE";
/// The default ephemeral storage of a `kubernetes` member.
pub const DEFAULT_EPHEMERAL_BYTES: u64 = 20 << 30;
/// The policy of the pass.
fn policy() -> Policy {
    Policy::default()
}

/// The drain grace a `kubernetes` member's object is made with: the pass's own, in whole seconds rounded up. A
/// graceful stop keeps it, so it must not end before the pass's kill.
fn drain_grace_seconds() -> u32 {
    let grace = policy().drain_grace;
    let whole = grace.as_secs() + i64::from(grace.subsec_nanos() > 0);
    u32::try_from(whole).unwrap_or(u32::MAX)
}
/// The longest one lookup of a member's Service name takes.
const LOOKUP_BOUND: Duration = Duration::from_secs(2);

/// How often the loop looks for the install before `init`.
pub const WAIT_INSTALL: Duration = Duration::from_secs(5);

/// The `local` compute settings ([`LOCAL_ENGINE`] and the rest).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalComputes {
    /// The engine members run.
    pub engine: MemberEngine,
    /// Where and how they run.
    pub local: LocalConfig,
}

impl LocalComputes {
    /// The settings through `var`; `None` when [`LOCAL_ENGINE`] is unset or empty.
    ///
    /// # Errors
    /// [`ServeError::Config`] naming the variable that is missing or malformed.
    pub fn from_vars(var: &impl Fn(&str) -> Option<String>) -> Result<Option<Self>, ServeError> {
        let set = |name: &str| var(name).filter(|v| !v.is_empty());
        let access_check = match set(LOCAL_ENGINE_ACCESS_CHECK) {
            None => false,
            Some(text) => boolean(LOCAL_ENGINE_ACCESS_CHECK, &text)?,
        };
        let Some(binary) = set(LOCAL_ENGINE) else {
            if access_check {
                return Err(ServeError::Config(format!(
                    "{LOCAL_ENGINE_ACCESS_CHECK} is true but {LOCAL_ENGINE} is not set: only members of the local \
                     backend can ask before they open a session"
                )));
            }
            return Ok(None);
        };
        let required = |name: &str| {
            set(name).ok_or_else(|| {
                ServeError::Config(format!("{name} is not set (required with {LOCAL_ENGINE})"))
            })
        };
        let member_id = boolean(LOCAL_ENGINE_MEMBER_ID, &required(LOCAL_ENGINE_MEMBER_ID)?)?;
        let catalogs = match set(LOCAL_ENGINE_CATALOGS) {
            None => false,
            Some(text) => boolean(LOCAL_ENGINE_CATALOGS, &text)?,
        };
        let statements = match set(LOCAL_ENGINE_STATEMENTS) {
            None => false,
            Some(text) => boolean(LOCAL_ENGINE_STATEMENTS, &text)?,
        };
        let pipelines = match set(LOCAL_ENGINE_PIPELINES) {
            None => false,
            Some(text) => boolean(LOCAL_ENGINE_PIPELINES, &text)?,
        };
        let ports_text = required(LOCAL_PORTS)?;
        let bad_ports = || {
            ServeError::Config(format!(
                "{LOCAL_PORTS}: `{ports_text}` is not first-last with first <= last"
            ))
        };
        let (first, last) = ports_text.split_once('-').ok_or_else(bad_ports)?;
        let (first, last) = (
            first.trim().parse::<u16>().map_err(|_| bad_ports())?,
            last.trim().parse::<u16>().map_err(|_| bad_ports())?,
        );
        if first > last {
            return Err(bad_ports());
        }
        if first == last {
            return Err(ServeError::Config(format!(
                "{LOCAL_PORTS}: `{ports_text}` is one port; a member takes two"
            )));
        }
        let host = match set(LOCAL_HOST) {
            None => IpAddr::from([127, 0, 0, 1]),
            Some(text) => text.parse().map_err(|_| {
                ServeError::Config(format!("{LOCAL_HOST}: `{text}` is not an IP address"))
            })?,
        };
        Ok(Some(Self {
            engine: MemberEngine {
                artifact: EngineArtifact::Binary(PathBuf::from(binary)),
                version: required(LOCAL_ENGINE_VERSION)?,
                member_id,
                catalogs,
                access_check,
                statements,
                pipelines,
            },
            local: LocalConfig {
                root: PathBuf::from(required(LOCAL_ROOT)?),
                ports: first..=last,
                host,
                advertised_host: match set(LOCAL_ADVERTISED_HOST) {
                    None => Some("localhost".into()),
                    Some(host) => (host != "none").then_some(host),
                },
                cgroup: set(LOCAL_CGROUP).map(PathBuf::from),
                local_users: None,
                log_writer: set(LOCAL_LOG_WRITER).map(PathBuf::from),
            },
        }))
    }
}

/// `true` or `false`, the text of the variable `name`.
pub(crate) fn boolean(name: &str, text: &str) -> Result<bool, ServeError> {
    match text {
        "false" => Ok(false),
        "true" => Ok(true),
        other => Err(ServeError::Config(format!(
            "{name}: `{other}` is not true or false"
        ))),
    }
}

/// The `kubernetes` compute settings ([`KUBERNETES_NAMESPACE`] and the rest).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KubernetesComputes {
    /// The engine members run.
    pub engine: MemberEngine,
    /// Where and how they run.
    pub kubernetes: KubernetesConfig,
}

impl KubernetesComputes {
    /// The settings through `var`; `None` when neither [`KUBERNETES_NAMESPACE`] nor [`KUBERNETES_NAMESPACE_PREFIX`]
    /// is set.
    ///
    /// # Errors
    /// [`ServeError::Config`] naming the variable that is missing or malformed.
    pub fn from_vars(var: &impl Fn(&str) -> Option<String>) -> Result<Option<Self>, ServeError> {
        let set = |name: &str| var(name).filter(|v| !v.is_empty());
        let (selector, placement) = match (
            set(KUBERNETES_NAMESPACE),
            set(KUBERNETES_NAMESPACE_PREFIX),
        ) {
            (None, None) => return Ok(None),
            (Some(_), Some(_)) => {
                return Err(ServeError::Config(format!(
                    "{KUBERNETES_NAMESPACE} and {KUBERNETES_NAMESPACE_PREFIX} are both set: members run in one \
                         namespace, or in one per organization"
                )));
            }
            (Some(namespace), None) => (KUBERNETES_NAMESPACE, Placement::Shared { namespace }),
            (None, Some(text)) => {
                let prefix = NamespacePrefix::parse(&text).map_err(|e| {
                    ServeError::Config(format!("{KUBERNETES_NAMESPACE_PREFIX}: `{text}`: {e}"))
                })?;
                (
                    KUBERNETES_NAMESPACE_PREFIX,
                    Placement::PerOrganization { prefix },
                )
            }
        };
        let required = |name: &str| {
            set(name).ok_or_else(|| {
                ServeError::Config(format!("{name} is not set (required with {selector})"))
            })
        };
        let image = required(KUBERNETES_IMAGE)?;
        if !image.contains("@sha256:") {
            return Err(ServeError::Config(format!(
                "{KUBERNETES_IMAGE}: `{image}` is not pinned by digest"
            )));
        }
        let ephemeral = match set(KUBERNETES_EPHEMERAL_BYTES) {
            None => DEFAULT_EPHEMERAL_BYTES,
            Some(text) => text.parse().ok().filter(|n| *n > 0).ok_or_else(|| {
                ServeError::Config(format!(
                    "{KUBERNETES_EPHEMERAL_BYTES}: `{text}` is not a number of bytes above 0"
                ))
            })?,
        };
        Ok(Some(Self {
            engine: MemberEngine {
                artifact: EngineArtifact::Image(image),
                version: required(KUBERNETES_ENGINE_VERSION)?,
                member_id: boolean(
                    KUBERNETES_ENGINE_MEMBER_ID,
                    &required(KUBERNETES_ENGINE_MEMBER_ID)?,
                )?,
                // The operator takes no compute-internal URL yet, so there is nothing to declare them at, nor to ask.
                catalogs: false,
                access_check: false,
                statements: false,
                pipelines: false,
            },
            kubernetes: KubernetesConfig {
                placement,
                runtime_class: set(KUBERNETES_RUNTIME_CLASS),
                ephemeral_storage_bytes: BTreeMap::new(),
                default_ephemeral_storage_bytes: ephemeral,
                drain_grace_seconds: drain_grace_seconds(),
                queue_name: set(KUBERNETES_QUEUE),
            },
        }))
    }
}

/// The compute settings of the one backend `serve` runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Computes {
    /// Members are children of `platformd`.
    Local(LocalComputes),
    /// Members are `KrishivCluster` objects.
    Kubernetes(KubernetesComputes),
    /// Members run where a backend that this binary links puts them.
    Plugged(Plugged),
}

/// A linked backend and the engine its members run, asked of it once.
#[derive(Clone)]
pub struct Plugged {
    engine: MemberEngine,
    computes: Arc<dyn PluggedComputes>,
}

impl Plugged {
    /// The settings of `computes`.
    #[must_use]
    pub fn new(computes: Arc<dyn PluggedComputes>) -> Self {
        Self {
            engine: computes.engine(),
            computes,
        }
    }
}

impl std::fmt::Debug for Plugged {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Plugged")
            .field("engine", &self.engine)
            .finish_non_exhaustive()
    }
}

impl PartialEq for Plugged {
    fn eq(&self, other: &Self) -> bool {
        self.engine == other.engine && Arc::ptr_eq(&self.computes, &other.computes)
    }
}

impl Eq for Plugged {}

/// What an error calls a linked backend, which no variable selected.
const LINKED: &str = "the compute backend this binary links";

impl Computes {
    /// The settings through `var`; `None` when neither backend is configured.
    ///
    /// # Errors
    /// [`ServeError::Config`] for a missing or malformed variable, or when both backends are configured.
    pub fn from_vars(var: &impl Fn(&str) -> Option<String>) -> Result<Option<Self>, ServeError> {
        match (
            LocalComputes::from_vars(var)?,
            KubernetesComputes::from_vars(var)?,
        ) {
            (Some(_), Some(kubernetes)) => Err(ServeError::Config(format!(
                "{LOCAL_ENGINE} and {} are both set: a platformd runs one backend",
                Self::Kubernetes(kubernetes).selector()
            ))),
            (Some(local), None) => Ok(Some(Self::Local(local))),
            (None, Some(kubernetes)) => Ok(Some(Self::Kubernetes(kubernetes))),
            (None, None) => Ok(None),
        }
    }

    /// The backend's kind (`computes.backend`).
    #[must_use]
    pub fn backend(&self) -> &'static str {
        self.engine().backend()
    }

    /// `configured`, or the backend `plugged` that the binary links.
    ///
    /// # Errors
    /// [`ServeError::Config`] when there are both.
    pub fn or_plugged(
        configured: Option<Self>,
        plugged: Option<&Arc<dyn PluggedComputes>>,
    ) -> Result<Option<Self>, ServeError> {
        match (configured, plugged) {
            (Some(configured), Some(_)) => Err(ServeError::Config(format!(
                "{} is set, but this binary links a compute backend of its own: unset it",
                configured.selector()
            ))),
            (None, Some(plugged)) => Ok(Some(Self::Plugged(Plugged::new(Arc::clone(plugged))))),
            (configured, None) => Ok(configured),
        }
    }

    /// The variable that selected it, or what an error calls a linked one.
    #[must_use]
    pub fn selector(&self) -> &'static str {
        match self {
            Self::Local(_) => LOCAL_ENGINE,
            Self::Kubernetes(c) => match c.kubernetes.placement {
                Placement::Shared { .. } => KUBERNETES_NAMESPACE,
                Placement::PerOrganization { .. } => KUBERNETES_NAMESPACE_PREFIX,
            },
            Self::Plugged(_) => LINKED,
        }
    }

    /// The engine settings a compute may have: those that resolve to the one installed engine, which every member runs.
    ///
    /// # Errors
    /// [`ServeError::Config`] when the configured version is not `MAJOR.MINOR.PATCH[-PRE]`.
    pub fn engines(&self) -> Result<EngineCatalog, ServeError> {
        let name = match self {
            Self::Local(_) => LOCAL_ENGINE_VERSION,
            Self::Kubernetes(_) => KUBERNETES_ENGINE_VERSION,
            Self::Plugged(_) => LINKED,
        };
        Version::parse(&self.engine().version)
            .map(EngineCatalog::installed)
            .map_err(|e| ServeError::Config(format!("{name}: {e}")))
    }

    /// Refuses members that are to ask `platformd` before they open a session when there is no listener they can
    /// ask at (`listening` is `false`): they would have to run unchecked, or not at all.
    /// `None` (no compute loop) has no members to ask.
    ///
    /// # Errors
    /// [`ServeError::Config`] naming both variables.
    pub fn check_access_check(computes: Option<&Self>, listening: bool) -> Result<(), ServeError> {
        if let Some(computes) = computes.filter(|c| c.engine().access_check)
            && !listening
        {
            let asks = match computes {
                Self::Plugged(_) => LINKED,
                _ => LOCAL_ENGINE_ACCESS_CHECK,
            };
            return Err(ServeError::Config(format!(
                "{asks} has members ask platformd first, but {LISTEN_COMPUTE_INTERNAL} is not set: members ask at that \
                 listener before they open a session"
            )));
        }
        Ok(())
    }

    fn engine(&self) -> &MemberEngine {
        match self {
            Self::Local(c) => &c.engine,
            Self::Kubernetes(c) => &c.engine,
            Self::Plugged(c) => &c.engine,
        }
    }
}

/// The admin probe at an address the member's Service name resolves to: what a [`KubernetesBackend`] checks a member
/// ready with. Only `serve` makes one, with the install's trust.
pub struct ServiceProbe(AdminProbe);

impl std::fmt::Debug for ServiceProbe {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ServiceProbe").finish_non_exhaustive()
    }
}

impl kubernetes::ReadyProbe for ServiceProbe {
    async fn probe(&self, admin: &str, member: MemberId) -> Option<kubernetes::Identity> {
        let address = tokio::time::timeout(LOOKUP_BOUND, tokio::net::lookup_host(admin))
            .await
            .ok()?
            .ok()?
            .next()?;
        let identity = self.0.probe(address, member).await?;
        Some(kubernetes::Identity {
            member: identity.member,
        })
    }
}

/// The signer's keys and tokens for the members (see [`MemberCredentials`]), each asked of the signer of that moment.
struct SignerCredentials(SignerSlot);

impl SignerCredentials {
    fn signer(&self) -> Result<Arc<Signer>, krishiv_platform_computes::backend::BackendError> {
        self.0.get().ok_or_else(
            || krishiv_platform_computes::backend::BackendError::Unavailable {
                reason: "the platform signer is not loaded".to_owned(),
            },
        )
    }
}

impl MemberCredentials for SignerCredentials {
    fn verification_keys(
        &self,
    ) -> Result<String, krishiv_platform_computes::backend::BackendError> {
        self.signer()?.jwks().map_err(|e| {
            krishiv_platform_computes::backend::BackendError::Unavailable {
                reason: e.to_string(),
            }
        })
    }

    fn member_token(
        &self,
        key: &krishiv_platform_computes::claims::ComputeKey,
        member: krishiv_platform_computes::backend::MemberId,
    ) -> Result<
        krishiv_platform_computes::backend::MemberToken,
        krishiv_platform_computes::backend::BackendError,
    > {
        self.signer()?
            .compute_internal_token(key.org_id, key.workspace_id, member.0, SystemTime::now())
            .map(krishiv_platform_computes::backend::MemberToken::new)
            .map_err(
                |e| krishiv_platform_computes::backend::BackendError::Unavailable {
                    reason: e.to_string(),
                },
            )
    }
}

/// The signer's two readers in this process.
pub(crate) struct SignerReaders {
    /// The key set of the compute-internal listener's verifier, asked to reload once the signer's key is published,
    /// so a member's first token is known; `None` when `serve` has no such listener.
    pub(crate) keys: Option<PlatformKeys>,
    /// Where the public listener's compute token route finds the signer, from its publish on.
    pub(crate) slot: SignerSlot,
}

/// Who in this process waits for the install's signer, which the compute loop loads.
pub(crate) struct SignerUsers {
    /// The compute-internal listener's verifier's key set: asked to reload, so a member's first token is known.
    pub(crate) keys: Option<PlatformKeys>,
}

impl SignerUsers {
    /// The signer is there and its key is published.
    fn announce(&self) {
        if let Some(keys) = &self.keys {
            keys.reload_soon();
        }
    }
}

/// Gives the install's admission row the settings file's bounds.
async fn start_limits(store: &Store, admission: &Admission) -> Result<(), StoreError> {
    let mut tx = store.cross_organization().await?;
    start_queue::set_limits(&mut tx, admission.slots()).await?;
    tx.commit().await?;
    Ok(())
}

/// Runs the compute loop until `stop` (see the module doc). Every failure before the executor serves (no install
/// yet, the signer, its publish, the install id, the backend's start) is logged and tried again after
/// [`WAIT_INSTALL`]; it never ends the process, and a fixed cause (a cgroup delegated, a volume mounted) is picked up
/// at the next try. `compute_internal` is the base URL members reach the compute-internal listener at
/// ([`LocalBackend::with_compute_internal`]); `None` when `serve` has no such listener. `users` learn of the
/// signer once its key is published. `storage_folder` is the managed storage root's folder; `None` when `serve` has
/// none. `admission` has the bounds of the limit on starts at once, written before the first pass, and when a start is
/// slow. `metrics` counts how long starts waited. `listener_names` are the program-internal listener's
/// ([`PlatformSpecs::new`]).
#[expect(
    clippy::too_many_arguments,
    reason = "one call site, which hands over what `serve` started"
)]
pub(crate) async fn run(
    store: Store,
    authority: Arc<InstallAuthority>,
    computes: Computes,
    compute_internal: Option<String>,
    users: SignerUsers,
    storage_folder: Option<PathBuf>,
    readers: SignerReaders,
    admission: Admission,
    sizes: SizeList,
    metrics: Arc<Metrics>,
    ingest: IngestService,
    listener_names: ListenerNames,
    stop: impl Future<Output = ()> + Send,
) {
    tokio::pin!(stop);
    let (certificates, install, backend) = loop {
        let started = match start(
            &store,
            &authority,
            &computes,
            compute_internal.as_deref(),
            &readers,
        )
        .await
        {
            Ok(Some(ready)) => start_limits(&store, &admission)
                .await
                .map(|()| Some(ready))
                .map_err(|e| format!("the limits on starts: {e}")),
            other => other,
        };
        match started {
            Ok(Some(ready)) => {
                if readers.slot.get().is_some() {
                    users.announce();
                }
                break ready;
            }
            Ok(None) => {}
            Err(e) => log("compute_loop_failed", &e),
        }
        tokio::select! {
            () = &mut stop => return,
            () = tokio::time::sleep(WAIT_INSTALL) => {}
        }
    };
    warn_old_members(&store).await;
    let engine = computes.engine().clone();
    let engine_catalogs = engine.catalogs;
    let engine_access_check = engine.access_check;
    let engine_statements = engine.statements;
    let specs = PlatformSpecs::new(
        engine,
        sizes,
        certificates,
        Arc::new(SignerCredentials(readers.slot.clone())),
        listener_names,
    )
    .with_groups(store.clone());
    let specs = match catalog_wiring(engine_catalogs, compute_internal.as_deref(), storage_folder) {
        Some(wiring) => {
            log(
                "compute_loop",
                &format!(
                    "members declare catalogs at {}; new members reach them {}",
                    wiring.iceberg_root,
                    if engine_statements {
                        "as each statement's owner"
                    } else {
                        "with the member token"
                    }
                ),
            );
            specs.with_catalogs(store.clone(), wiring)
        }
        None => {
            log(
                "compute_loop",
                &format!(
                    "members declare no catalogs: needs {LOCAL_ENGINE_CATALOGS}=true, the compute-internal \
                     listener and the managed storage root"
                ),
            );
            specs
        }
    };
    log(
        "compute_loop",
        if engine_access_check {
            "members started from now on ask before they open a session; a member that already runs does so once its \
             compute is restarted"
        } else {
            "members started from now on open sessions without asking: no engine with the session-open check"
        },
    );
    match backend {
        Backend::Local(backend) => {
            // The collectors of the members' event files (`crate::event_collectors`), aborted with this loop;
            // each resumes from its buffer file at the next start.
            let collectors = Arc::new(EventCollectors::new(
                store.clone(),
                ingest,
                backend.config().root.clone(),
            ));
            let backend = backend.with_events_drain(collectors.clone());
            let executing = execute(
                &store, &authority, &readers, &backend, install, &specs, &admission, &metrics, stop,
            );
            tokio::select! {
                () = executing => {}
                () = collectors.watch() => {}
            }
        }
        Backend::Any(backend) => {
            execute(
                &store, &authority, &readers, &backend, install, &specs, &admission, &metrics, stop,
            )
            .await
        }
    }
}

/// Serves the computes of `backend` until `stop`, starting no more at once than `admission` lets, and sweeps the
/// orphans it holds for `install`; `metrics` counts how long starts waited and the orphans left.
#[expect(
    clippy::too_many_arguments,
    reason = "one call site per backend, which hands over what `run` started"
)]
async fn execute<B: ComputeBackend>(
    store: &Store,
    authority: &InstallAuthority,
    readers: &SignerReaders,
    backend: &B,
    install: InstallId,
    specs: &PlatformSpecs,
    admission: &Admission,
    metrics: &Metrics,
    stop: impl Future<Output = ()> + Send,
) {
    let executor = Executor {
        store,
        holder: Uuid::new_v4(),
        backend,
        specs,
        clock: Timestamp::now,
        policy: Policy {
            start_target: admission.start_target(),
            ..policy()
        },
        local_users: None,
        on_failure: |f| {
            log(
                "compute_member_failed",
                &format!(
                    "compute {} ({}) of workspace {}, member {}: {}: {}",
                    f.compute_name,
                    f.key.compute_id,
                    f.key.workspace_id,
                    f.member_id,
                    f.reason,
                    f.message
                ),
            );
        },
        metrics,
    };
    log("compute_loop", "serving");
    let serving = executor.serve(stop, |pass| {
        if let Err(e) = pass {
            log_error("compute_pass_failed", None, e);
        }
    });
    let mut sweeper = Sweeper::new(store, backend, install, Timestamp::now, metrics);
    let sweeping = sweeper.serve(log_sweep);
    tokio::select! {
        () = serving => {}
        () = signer_keys(store, authority, readers).run() => {}
        () = sweeping => {}
    }
}

/// Logs what a sweep removed, and what it could not.
fn log_sweep(sweep: &Result<Swept, SweepError>) {
    match sweep {
        Ok(swept) => {
            for m in &swept.removed {
                log("compute_orphan_removed", &format!("member {}", m.0));
            }
            for (m, e) in &swept.failed {
                log(
                    "compute_orphan_failed",
                    &format!("member {}: {}", m.0, error_text(e)),
                );
            }
        }
        Err(e) => log_error("compute_sweep_failed", None, e),
    }
}

/// The catalogs a member declares: the compute-internal listener's Iceberg root under `compute_internal` (its base
/// URL, no final `/`, also the statement path's listener root) and the managed root's `storage_folder`; `None` without either, or when the engine does not
/// take the catalog settings (`engine_catalogs`, [`LOCAL_ENGINE_CATALOGS`]).
pub(crate) fn catalog_wiring(
    engine_catalogs: bool,
    compute_internal: Option<&str>,
    storage_folder: Option<PathBuf>,
) -> Option<CatalogWiring> {
    if !engine_catalogs {
        return None;
    }
    let listener_root = compute_internal?.trim_end_matches('/');
    Some(CatalogWiring {
        iceberg_root: format!("{listener_root}{ICEBERG_ROOT}/"),
        storage_folder: storage_folder?,
        listener_root: listener_root.to_owned(),
    })
}

/// The signer's keys of this install, for `readers`.
fn signer_keys<'a>(
    store: &'a Store,
    authority: &InstallAuthority,
    readers: &'a SignerReaders,
) -> SignerKeys<'a> {
    SignerKeys::new(
        store,
        authority.dir().to_path_buf(),
        &readers.slot,
        readers.keys.as_ref(),
    )
}

/// The opened backend.
enum Backend {
    Local(Box<LocalBackend<AdminProbe>>),
    Any(AnyBackend),
}

/// What the executor needs: the program certificates, the install and the opened backend.
type Started = (ProgramCertificates, InstallId, Backend);

/// One try of everything before the executor serves; `None` before `init`, an error (the reason, logged) to try
/// again.
async fn start(
    store: &Store,
    authority: &InstallAuthority,
    computes: &Computes,
    compute_internal: Option<&str>,
    readers: &SignerReaders,
) -> Result<Option<Started>, String> {
    let Some(certificates) = prepare(store, authority, readers)
        .await
        .map_err(|e| error_text(&e))?
    else {
        return Ok(None);
    };
    let install = Uuid::parse_str(certificates.authority().install())
        .map(InstallId)
        .map_err(|_| "the install authority's install is not an id".to_owned())?;
    let trust = Arc::new(RecordedTrust::new(store.clone()));
    let presented = certificates.clone();
    let mut probe = AdminProbe::new(Arc::new(move |member| {
        let (certificates, trust) = (presented.clone(), Arc::clone(&trust));
        Box::pin(async move { trust.tls(&certificates, member).await })
    }));
    if !computes.engine().member_id {
        probe = probe.with_unnamed_members();
    }
    let backend = match computes {
        Computes::Local(computes) => {
            let config = computes.local.clone();
            let backend =
                tokio::task::spawn_blocking(move || LocalBackend::new(config, install, probe))
                    .await
                    .map_err(|e| format!("the local backend: {e}"))?
                    .map_err(|e| format!("the local backend: {e}"))?;
            Backend::Local(Box::new(match compute_internal {
                Some(url) => backend.with_compute_internal(url),
                None => backend,
            }))
        }
        Computes::Kubernetes(computes) => {
            let config = computes.kubernetes.clone();
            let cluster = KubeApi::from_environment()
                .await
                .map_err(|e| format!("the kubernetes client: {e}"))?;
            Backend::Any(AnyBackend::new(KubernetesBackend::new(
                config,
                install,
                cluster,
                ServiceProbe(probe),
            )))
        }
        Computes::Plugged(plugged) => {
            let with = OpenComputes {
                install,
                probe: ServiceProbe(probe),
                compute_internal: compute_internal.map(str::to_owned),
            };
            let opened = plugged.computes.open(with).await;
            let opened = opened.map_err(|e| format!("the linked compute backend: {e}"))?;
            Backend::Any(AnyBackend::new(Reachable::new(opened)))
        }
    };
    Ok(Some((certificates, install, backend)))
}

/// The program certificates, once the signer is made or read, its keys are in the database and `readers` have it; `None`
/// before `init`.
async fn prepare(
    store: &Store,
    authority: &InstallAuthority,
    readers: &SignerReaders,
) -> Result<Option<ProgramCertificates>, ServeError> {
    let Some(certificates) = authority.certificates().await? else {
        return Ok(None);
    };
    signer_keys(store, authority, readers)
        .pass(SystemTime::now(), Missing::Make)
        .await?;
    Ok(Some(certificates))
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use jiff::SignedDuration;

    use super::*;

    fn vars(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        move |name| map.get(name).cloned()
    }

    #[test]
    fn members_declare_catalogs_only_with_an_engine_that_takes_them_a_listener_and_a_root() {
        let folder = PathBuf::from("/var/lib/krishiv/lake");
        let wiring = catalog_wiring(true, Some("http://127.0.0.1:7443"), Some(folder.clone()));
        assert_eq!(
            wiring.as_ref().map(|w| w.iceberg_root.as_str()),
            Some("http://127.0.0.1:7443/internal/compute/v1/iceberg/")
        );
        assert_eq!(
            wiring.as_ref().map(|w| w.listener_root.as_str()),
            Some("http://127.0.0.1:7443")
        );
        assert_eq!(wiring.map(|w| w.storage_folder), Some(folder.clone()));
        assert_eq!(
            catalog_wiring(true, Some("http://[::1]:7443/"), Some(folder.clone()))
                .map(|w| w.iceberg_root),
            Some("http://[::1]:7443/internal/compute/v1/iceberg/".to_owned()),
            "a final `/` on the base is not doubled"
        );
        assert!(
            catalog_wiring(false, Some("http://127.0.0.1:7443"), Some(folder.clone())).is_none(),
            "an engine without the catalog settings refuses them at start: none declared"
        );
        assert!(
            catalog_wiring(true, None, Some(folder)).is_none(),
            "no listener"
        );
        assert!(
            catalog_wiring(true, Some("http://127.0.0.1:7443"), None).is_none(),
            "no storage root"
        );
    }

    #[test]
    fn one_backend_is_selected_by_its_variable_and_never_both() -> Result<(), String> {
        let image = format!("registry.example/krishiv@sha256:{}", "a".repeat(64));
        let kube = [
            (KUBERNETES_NAMESPACE, "krishiv-computes"),
            (KUBERNETES_IMAGE, image.as_str()),
            (KUBERNETES_ENGINE_VERSION, "0.3.1"),
            (KUBERNETES_ENGINE_MEMBER_ID, "true"),
        ];
        let got = Computes::from_vars(&vars(&kube))
            .map_err(|e| e.to_string())?
            .ok_or("no backend")?;
        assert_eq!(got.backend(), kubernetes::KIND);
        assert_eq!(got.selector(), KUBERNETES_NAMESPACE);
        let Computes::Kubernetes(got) = got else {
            return Err("not kubernetes".to_owned());
        };
        assert_eq!(got.engine.artifact, EngineArtifact::Image(image.clone()));
        assert!(!got.engine.catalogs, "nothing to declare them at");
        assert_eq!(
            got.kubernetes.default_ephemeral_storage_bytes,
            DEFAULT_EPHEMERAL_BYTES
        );
        assert_eq!(got.kubernetes.queue_name, None);
        assert!(
            SignedDuration::from_secs(i64::from(got.kubernetes.drain_grace_seconds))
                >= policy().drain_grace,
            "a graceful stop is not cut before the pass's kill"
        );

        // A namespace of each organization's own, and the runtime of the members' pods.
        let mut apart = kube.to_vec();
        apart[0] = (KUBERNETES_NAMESPACE_PREFIX, "krishiv-org-");
        apart.push((KUBERNETES_RUNTIME_CLASS, "gvisor"));
        let got = Computes::from_vars(&vars(&apart)).map_err(|e| e.to_string())?;
        let got = got.ok_or("no backend")?;
        assert_eq!(got.selector(), KUBERNETES_NAMESPACE_PREFIX);
        let Computes::Kubernetes(got) = got else {
            return Err("not kubernetes".to_owned());
        };
        assert!(matches!(
            &got.kubernetes.placement,
            Placement::PerOrganization { prefix } if prefix.as_str() == "krishiv-org-"
        ));
        assert_eq!(got.kubernetes.runtime_class.as_deref(), Some("gvisor"));
        apart.push((KUBERNETES_NAMESPACE, "krishiv-computes"));
        let error = Computes::from_vars(&vars(&apart))
            .err()
            .ok_or("one namespace and one of each organization's own")?;
        assert!(
            error.to_string().contains(KUBERNETES_NAMESPACE_PREFIX),
            "{error}"
        );
        for bad in ["Krishiv-", "krishiv", "-", &format!("{}-", "k".repeat(37))] {
            let mut pairs = kube.to_vec();
            pairs[0] = (KUBERNETES_NAMESPACE_PREFIX, bad);
            let error = Computes::from_vars(&vars(&pairs))
                .err()
                .ok_or_else(|| format!("the prefix {bad} is accepted"))?;
            assert!(
                error.to_string().contains(KUBERNETES_NAMESPACE_PREFIX),
                "{error}"
            );
        }

        for skip in 1..kube.len() {
            let mut pairs = kube.to_vec();
            let (name, _) = pairs.remove(skip);
            let error = Computes::from_vars(&vars(&pairs))
                .err()
                .ok_or_else(|| format!("{name} is not required"))?;
            assert!(error.to_string().contains(name), "{error}");
        }
        for (name, bad) in [
            (KUBERNETES_IMAGE, "registry.example/krishiv:0.3.1"),
            (KUBERNETES_ENGINE_MEMBER_ID, "yes"),
            (KUBERNETES_EPHEMERAL_BYTES, "0"),
            (KUBERNETES_EPHEMERAL_BYTES, "20Gi"),
        ] {
            let mut pairs: Vec<_> = kube.iter().copied().filter(|(n, _)| *n != name).collect();
            pairs.push((name, bad));
            let error = Computes::from_vars(&vars(&pairs))
                .err()
                .ok_or_else(|| format!("{name}={bad} is accepted"))?;
            assert!(error.to_string().contains(name), "{error}");
        }

        let mut both = kube.to_vec();
        both.extend([
            (LOCAL_ENGINE, "/bin/krishiv"),
            (LOCAL_ENGINE_VERSION, "0.3.1"),
            (LOCAL_ROOT, "/var/lib/platformd/computes"),
            (LOCAL_PORTS, "20000-20099"),
            (LOCAL_ENGINE_MEMBER_ID, "false"),
        ]);
        assert!(Computes::from_vars(&vars(&both)).is_err(), "two backends");
        assert_eq!(Computes::from_vars(&vars(&[])).ok(), Some(None));
        Ok(())
    }

    /// A linked backend that is never opened.
    struct Linked(MemberEngine);

    impl PluggedComputes for Linked {
        fn engine(&self) -> MemberEngine {
            self.0.clone()
        }

        fn open(
            &self,
            _: OpenComputes,
        ) -> std::pin::Pin<Box<dyn Future<Output = Result<AnyBackend, String>> + Send + '_>>
        {
            Box::pin(async { Err("not opened here".to_owned()) })
        }
    }

    #[test]
    fn a_linked_backend_is_used_and_never_beside_a_configured_one() -> Result<(), String> {
        let local = Computes::from_vars(&vars(&[
            (LOCAL_ENGINE, "/bin/krishiv"),
            (LOCAL_ENGINE_VERSION, "0.3.1"),
            (LOCAL_ENGINE_MEMBER_ID, "false"),
            (LOCAL_ROOT, "/var/lib/platformd/computes"),
            (LOCAL_PORTS, "20000-20099"),
        ]))
        .map_err(|e| e.to_string())?
        .ok_or("no backend")?;
        let mut engine = local.engine().clone();
        engine.artifact = EngineArtifact::Image("registry.example/krishiv".to_owned());
        engine.access_check = true;
        let linked: Arc<dyn PluggedComputes> = Arc::new(Linked(engine));

        let both = Computes::or_plugged(Some(local.clone()), Some(&linked));
        assert!(both.is_err_and(|e| e.to_string().contains(LOCAL_ENGINE)));
        assert_eq!(
            Computes::or_plugged(Some(local.clone()), None).ok(),
            Some(Some(local))
        );
        assert_eq!(Computes::or_plugged(None, None).ok(), Some(None));

        let used = Computes::or_plugged(None, Some(&linked)).map_err(|e| e.to_string())?;
        let got = used.as_ref().ok_or("the linked backend is not used")?;
        assert_eq!(got.backend(), kubernetes::KIND);
        assert!(got.engines().is_ok());
        // Its engine's members ask first, so they need the listener too.
        assert!(Computes::check_access_check(used.as_ref(), false).is_err());
        assert!(Computes::check_access_check(used.as_ref(), true).is_ok());
        Ok(())
    }

    #[test]
    fn the_engine_settings_are_those_of_the_installed_version() -> Result<(), String> {
        let image = format!("registry.example/krishiv@sha256:{}", "a".repeat(64));
        let made = |version: &'static str| {
            let kube = Computes::from_vars(&vars(&[
                (KUBERNETES_NAMESPACE, "krishiv-computes"),
                (KUBERNETES_IMAGE, image.as_str()),
                (KUBERNETES_ENGINE_VERSION, version),
                (KUBERNETES_ENGINE_MEMBER_ID, "true"),
            ]));
            let local = Computes::from_vars(&vars(&[
                (LOCAL_ENGINE, "/bin/krishiv"),
                (LOCAL_ENGINE_VERSION, version),
                (LOCAL_ROOT, "/var/lib/platformd/computes"),
                (LOCAL_PORTS, "20000-20099"),
                (LOCAL_ENGINE_MEMBER_ID, "false"),
            ]));
            [
                (KUBERNETES_ENGINE_VERSION, kube),
                (LOCAL_ENGINE_VERSION, local),
            ]
        };
        for (name, computes) in made("0.3.1") {
            let computes = computes.map_err(|e| e.to_string())?.ok_or(name)?;
            let engines = computes.engines().map_err(|e| e.to_string())?;
            let allowed: Vec<_> = engines.allowed().iter().map(ToString::to_string).collect();
            assert_eq!(allowed, ["0.3.1"], "{name}");
        }
        for (name, computes) in made("newest") {
            let computes = computes.map_err(|e| e.to_string())?.ok_or(name)?;
            let error = computes.engines().err().ok_or(name)?.to_string();
            assert!(error.contains(name), "{error}");
        }
        Ok(())
    }

    #[test]
    fn no_engine_is_no_loop_and_an_engine_needs_its_version_root_ports_and_member_id_flag()
    -> Result<(), String> {
        assert_eq!(LocalComputes::from_vars(&vars(&[])).ok(), Some(None));
        assert_eq!(
            LocalComputes::from_vars(&vars(&[(LOCAL_ENGINE, "")])).ok(),
            Some(None)
        );
        let base = [
            (LOCAL_ENGINE, "/bin/krishiv"),
            (LOCAL_ENGINE_VERSION, "0.3.1"),
            (LOCAL_ROOT, "/var/lib/platformd/computes"),
            (LOCAL_PORTS, "20000-20099"),
            (LOCAL_ENGINE_MEMBER_ID, "false"),
        ];
        for missing in [
            LOCAL_ENGINE_VERSION,
            LOCAL_ROOT,
            LOCAL_PORTS,
            LOCAL_ENGINE_MEMBER_ID,
        ] {
            let some: Vec<_> = base
                .iter()
                .copied()
                .filter(|(k, _)| *k != missing)
                .collect();
            let e = LocalComputes::from_vars(&vars(&some))
                .err()
                .map(|e| e.to_string());
            assert!(e.as_deref().is_some_and(|e| e.contains(missing)), "{e:?}");
        }
        let made = LocalComputes::from_vars(&vars(&base))
            .map_err(|e| e.to_string())?
            .ok_or("the base settings are complete")?;
        assert_eq!(made.local.ports, 20000..=20099);
        assert_eq!(made.local.host, IpAddr::from([127, 0, 0, 1]));
        assert_eq!(made.local.advertised_host.as_deref(), Some("localhost"));
        assert!(!made.engine.member_id);
        assert_eq!(made.local.cgroup, None);
        Ok(())
    }

    #[test]
    fn malformed_ports_hosts_and_member_id_flags_are_refused() -> Result<(), String> {
        let base = [
            (LOCAL_ENGINE, "/bin/krishiv"),
            (LOCAL_ENGINE_VERSION, "0.3.1"),
            (LOCAL_ROOT, "/r"),
        ];
        for (name, value) in [
            (LOCAL_PORTS, "20099-20000"),
            (LOCAL_PORTS, "20000"),
            (LOCAL_PORTS, "20000-20000"),
            (LOCAL_PORTS, "a-b"),
            (LOCAL_HOST, "not an address"),
            (LOCAL_ENGINE_MEMBER_ID, "yes"),
        ] {
            let mut all: Vec<_> = base.to_vec();
            if name != LOCAL_PORTS {
                all.push((LOCAL_PORTS, "20000-20001"));
            }
            if name != LOCAL_ENGINE_MEMBER_ID {
                all.push((LOCAL_ENGINE_MEMBER_ID, "false"));
            }
            all.push((name, value));
            let e = LocalComputes::from_vars(&vars(&all))
                .err()
                .map(|e| e.to_string());
            assert!(
                e.as_deref().is_some_and(|e| e.contains(name)),
                "{name}={value}: {e:?}"
            );
        }
        let mut on = base.to_vec();
        on.extend([
            (LOCAL_PORTS, "20000-20001"),
            (LOCAL_ENGINE_MEMBER_ID, "true"),
        ]);
        assert!(
            matches!(
                LocalComputes::from_vars(&vars(&on)),
                Ok(Some(LocalComputes {
                    engine: MemberEngine {
                        member_id: true,
                        catalogs: false,
                        ..
                    },
                    ..
                }))
            ),
            "the catalog settings are off unless the engine is said to take them"
        );
        on.push((LOCAL_ENGINE_CATALOGS, "true"));
        assert!(matches!(
            LocalComputes::from_vars(&vars(&on)),
            Ok(Some(LocalComputes {
                engine: MemberEngine { catalogs: true, .. },
                ..
            }))
        ));
        on.pop();
        on.push((LOCAL_ENGINE_CATALOGS, "yes"));
        assert!(matches!(
            LocalComputes::from_vars(&vars(&on)),
            Err(ServeError::Config(e)) if e.contains(LOCAL_ENGINE_CATALOGS)
        ));
        on.pop();
        assert!(
            matches!(
                LocalComputes::from_vars(&vars(&on)),
                Ok(Some(LocalComputes {
                    engine: MemberEngine {
                        statements: false,
                        ..
                    },
                    ..
                }))
            ),
            "the statement path is off unless the engine is said to take it"
        );
        on.push((LOCAL_ENGINE_STATEMENTS, "true"));
        assert!(matches!(
            LocalComputes::from_vars(&vars(&on)),
            Ok(Some(LocalComputes {
                engine: MemberEngine {
                    statements: true,
                    ..
                },
                ..
            }))
        ));
        on.pop();
        on.push((LOCAL_ENGINE_STATEMENTS, "1"));
        assert!(matches!(
            LocalComputes::from_vars(&vars(&on)),
            Err(ServeError::Config(e)) if e.contains(LOCAL_ENGINE_STATEMENTS)
        ));
        on.pop();
        for (text, takes) in [("true", true), ("false", false), ("", false)] {
            on.push((LOCAL_ENGINE_PIPELINES, text));
            let computes = Computes::from_vars(&vars(&on))
                .map_err(|e| e.to_string())?
                .ok_or("no engine was read")?;
            assert_eq!(computes.engine().pipelines, takes, "{text:?}");
            on.pop();
        }
        on.push((LOCAL_ENGINE_PIPELINES, "1"));
        assert!(matches!(
            LocalComputes::from_vars(&vars(&on)),
            Err(ServeError::Config(e)) if e.contains(LOCAL_ENGINE_PIPELINES)
        ));
        on.pop();
        for (text, asks) in [("true", true), ("false", false), ("", false)] {
            on.push((LOCAL_ENGINE_ACCESS_CHECK, text));
            let computes = Computes::from_vars(&vars(&on))
                .map_err(|e| e.to_string())?
                .ok_or("no engine was read")?;
            assert_eq!(computes.engine().access_check, asks, "{text:?}");
            // Members that are to ask need a listener to ask at: without one the start is refused.
            assert!(
                Computes::check_access_check(Some(&computes), true).is_ok(),
                "{text:?}"
            );
            match Computes::check_access_check(Some(&computes), false) {
                Err(ServeError::Config(e)) if asks => assert!(
                    e.contains(LOCAL_ENGINE_ACCESS_CHECK) && e.contains(LISTEN_COMPUTE_INTERNAL),
                    "{e}"
                ),
                answer => assert!(!asks && answer.is_ok(), "{text:?}: {answer:?}"),
            }
            on.pop();
        }
        on.push((LOCAL_ENGINE_ACCESS_CHECK, "yes"));
        assert!(matches!(
            LocalComputes::from_vars(&vars(&on)),
            Err(ServeError::Config(e)) if e.contains(LOCAL_ENGINE_ACCESS_CHECK)
        ));
        Ok(())
    }

    /// The access check is asked for but no `local` member would make it: refused, not left out.
    #[test]
    fn the_access_check_without_a_local_engine_refuses_the_start() {
        let kubernetes = [
            (KUBERNETES_NAMESPACE, "krishiv"),
            (KUBERNETES_IMAGE, "krishiv@sha256:00"),
            (KUBERNETES_ENGINE_VERSION, "0.3.0"),
            (KUBERNETES_ENGINE_MEMBER_ID, "true"),
        ];
        for backend in [&[][..], &kubernetes[..]] {
            for text in ["true", "yes"] {
                let mut all = backend.to_vec();
                all.push((LOCAL_ENGINE_ACCESS_CHECK, text));
                let answer = Computes::from_vars(&vars(&all));
                assert!(
                    matches!(&answer, Err(ServeError::Config(e)) if e.contains(LOCAL_ENGINE_ACCESS_CHECK)),
                    "{text}: {answer:?}"
                );
            }
            let mut all = backend.to_vec();
            all.push((LOCAL_ENGINE_ACCESS_CHECK, "false"));
            let answer = Computes::from_vars(&vars(&all));
            assert!(
                matches!(&answer, Ok(computes) if computes.is_none() == backend.is_empty()),
                "{answer:?}"
            );
        }
    }
}
