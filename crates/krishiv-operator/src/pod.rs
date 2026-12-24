// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The one Pod and the one Service of a `KrishivCompute` object. Pure: the object and the operator's configuration in,
//! the two objects out; the reconcile loop creates them.
//!
//! Everything about the Pod that is not a projection of `spec` is the operator's own and never comes from
//! `spec`: the restart policy, the security context, the service account token, the volumes, the mount paths,
//! the ports and the probe.
//!
//! - **One process lifetime**: `restartPolicy: Never`, owned by the object (controller reference).
//! - **Grace**: `terminationGracePeriodSeconds = spec.drainGraceSeconds`, so a drain, an eviction or Kueue's
//!   preemption gives the engine the same drain as the operator's own delete.
//! - **Sizes**: requests equal limits per container and the Pod's sum is the size exactly. The collector
//!   (a native sidecar: an init container with `restartPolicy: Always`) takes [`COLLECTOR`]; the engine takes the
//!   rest. The fetch init container takes [`COLLECTOR`] too and moves no sum (an init container counts as
//!   `max(init, sum of the others)`).
//! - **Ephemeral volumes**: `env` is `unpackedBytes` plus 10%, rounded up; `spill` is `ephemeralStorageBytes`
//!   less `env` and the collector's share.
//! - **Secrets**: mounted as whole directories (never `subPath`): `materialRef` in the stage container only,
//!   `memberTokenRef` in the stage and fetch containers, `collectorTokenRef` in the collector only.
//! - **Stage**: the init container runs the operator's own image as `krishiv-operator stage` ([`crate::stage`]),
//!   which copies `materialRef` and `memberTokenRef` into memory volumes the engine mounts read-only. The engine
//!   never mounts a Secret, and a rotated Secret reaches it only in a new Pod. Its share is the collector's and
//!   moves no sum.
//! - **Kueue**: `spec.queueName` becomes the Pod's `kueue.x-k8s.io/queue-name` label; the admission gate is
//!   Kueue's to add.
//! - **Ready**: the kubelet's `httpGet` on the engine's admin port, [`READY_PATH`], over HTTPS: with the
//!   TLS files set both of the engine's listeners speak TLS, and the kubelet does not check the certificate of a
//!   probe *(memory)*.
//! - **Settings**: the engine gets the operator's own `--conf` arguments (TLS files, spill
//!   directory), then the member's, which [`crate::settings::conf_args`] made from `engineConfigRef`.
//! - **Member label**: `krishiv.ai/member` on the Pod and Service, and so the Service's
//!   selector, is `spec.memberId`, never copied from the object's labels.
//! - **Fetch**: the init container runs the operator's own image as
//!   `krishiv-operator fetch`, given the archive hash, `unpackedBytes` and `fetch_max_entries` as its hard counts.

use std::collections::BTreeMap;

use k8s_openapi::api::core::v1::{
    Capabilities, ConfigMapVolumeSource, Container, ContainerPort, EmptyDirVolumeSource, EnvVar,
    HTTPGetAction, KeyToPath, Pod, PodSecurityContext, PodSpec, Probe, ResourceRequirements,
    SeccompProfile, SecretVolumeSource, SecurityContext, Service, ServicePort, ServiceSpec, Volume,
    VolumeMount,
};
use k8s_openapi::apimachinery::pkg::api::resource::Quantity;
use k8s_openapi::apimachinery::pkg::apis::meta::v1::ObjectMeta;
use k8s_openapi::apimachinery::pkg::util::intstr::IntOrString;
use krishiv_platform_compute_kubernetes::crd::{INSTALL_LABEL, KrishivCompute, KrishivComputeSpec};
use kube::Resource;

use crate::config::OperatorConfig;

/// The engine's Spark Connect port (as on `docker`).
pub const CONNECT_PORT: u16 = 15002;
/// The engine's admin port: `/readyz`, `/metrics` and the identity report `platformd`'s probe reads.
pub const ADMIN_PORT: u16 = 4040;
/// The readiness endpoint: `200` only once the server can plan a query. To be confirmed against the engine
/// before the operator lands (engine needs).
pub const READY_PATH: &str = "/readyz";
/// The Kueue queue label.
pub const QUEUE_LABEL: &str = "kueue.x-k8s.io/queue-name";
/// The labels (TA2.14) copied from the object to its Pod and Service; the member label also selects the Pod.
pub const COPIED_LABELS: [&str; 6] = [
    INSTALL_LABEL,
    "krishiv.ai/org",
    "krishiv.ai/workspace",
    "krishiv.ai/compute",
    "krishiv.ai/owner",
    MEMBER_LABEL,
];
/// The member label, the Service's selector with the install label; its value is `spec.memberId`.
pub const MEMBER_LABEL: &str = "krishiv.ai/member";
/// The object's own name on its Pod: in the Service's selector, so that two objects naming one member never
/// share Pods.
pub const COMPUTE_LABEL: &str = "krishiv.ai/compute";
/// The uid and gid every container runs as (`restricted`: never root).
pub const RUN_AS: i64 = 65_532;

/// The fetch init container's name (only with an environment).
pub const FETCH_CONTAINER: &str = "fetch";

/// The size limit of the `groups` volume: the document is one ConfigMap value, under 1 MiB, and is replaced whole.
const GROUPS_LIMIT: u64 = 4 << 20;

/// The stage init container's name.
pub const STAGE_CONTAINER: &str = "stage";

/// The size limit of each memory volume the stage fills: a Secret holds at most 1 MiB.
const STAGED_BYTES: u64 = 2 << 20;

/// The exit codes of `krishiv-operator fetch`, each read back as a reason word. Any
/// other non-zero code is `EnvironmentFetchFailed`.
pub mod fetch_exit {
    /// The archive's hash is not `archiveSha256`: `EnvironmentMismatch`.
    pub const MISMATCH: i32 = 3;
    /// Unpacked past `unpackedBytes` or the entry count: `EnvironmentOverSize`.
    pub const OVER_SIZE: i32 = 4;
    /// An entry the fetch refuses: `EnvironmentInvalid`.
    pub const INVALID: i32 = 5;
}

/// Mount paths inside the Pod.
pub mod paths {
    /// `materialRef`: certificate, key, verification keys and `client-ca.pem` (engine, staged copy).
    pub const IDENTITY: &str = "/var/run/krishiv/identity";
    /// The client certificates' anchor in [`IDENTITY`].
    pub const CLIENT_CA_FILE: &str = "client-ca.pem";
    /// The token's file in [`MEMBER_TOKEN`].
    pub const TOKEN_FILE: &str = "token";
    /// `memberTokenRef` (engine's staged copy, fetch).
    pub const MEMBER_TOKEN: &str = "/var/run/krishiv/member-token";
    /// The `materialRef` Secret as the stage container reads it.
    pub const IDENTITY_SOURCE: &str = "/var/run/krishiv/source/identity";
    /// The `memberTokenRef` Secret as the stage container reads it.
    pub const MEMBER_TOKEN_SOURCE: &str = "/var/run/krishiv/source/member-token";
    /// `collectorTokenRef` (collector).
    pub const COLLECTOR_TOKEN: &str = "/var/run/krishiv/collector-token";
    /// `engineConfigRef` (engine, read-only).
    pub const ENGINE_CONFIG: &str = "/etc/krishiv/engine";
    /// The `spill` volume: the engine's spill directory and its `TMPDIR` (the root filesystem is read-only).
    pub const SPILL: &str = "/var/run/krishiv/spill";
    /// The `groups` volume: the resource groups document, which the engine may replace.
    pub const GROUPS: &str = "/var/run/krishiv/groups";
    /// The `env` volume: the unpacked Python environment (fetch writes, engine reads).
    pub const ENV: &str = "/var/run/krishiv/env";
}

/// One container's fixed share (requests equal limits).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Share {
    /// CPU in thousandths of a core.
    pub cpu_millis: u32,
    /// Memory in bytes.
    pub memory_bytes: u64,
    /// Ephemeral storage in bytes.
    pub ephemeral_bytes: u64,
}

/// The token sidecar's name ([`crate::stage`]).
pub const RENEW_CONTAINER: &str = "token-renew";

/// The token sidecar's share: it copies one small file.
pub const RENEW: Share = Share {
    cpu_millis: 10,
    memory_bytes: 16 << 20,
    ephemeral_bytes: 16 << 20,
};

/// The collector's share, also the fetch and stage init containers'.
pub const COLLECTOR: Share = Share {
    cpu_millis: 100,
    memory_bytes: 128 << 20,
    ephemeral_bytes: 256 << 20,
};

/// Why no Pod is built for an object. `platformd`'s create refuses both before an object is written
/// (`KRISHIV_COMPUTE_SIZE_INVALID`, `KRISHIV_COMPUTE_ENVIRONMENT_TOO_LARGE`), so here they mean a hand-written or
/// stale object; the reconcile loop answers `Refused` and makes no Pod.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum BuildError {
    /// A size smaller than twice the collector's share in some dimension.
    #[error("size too small: {0} is under twice the collector's share")]
    SizeTooSmall(&'static str),
    /// The environment leaves less than half of `ephemeralStorageBytes` for spill.
    #[error(
        "environment too large: {env_bytes} bytes leave {spill_bytes} of {ephemeral_bytes} ephemeral bytes for \
         spill, under half"
    )]
    EnvironmentTooLarge {
        /// The `env` volume's size limit.
        env_bytes: u64,
        /// What is left for `spill`.
        spill_bytes: u64,
        /// `spec.size.ephemeralStorageBytes`.
        ephemeral_bytes: u64,
    },
    /// The object has no name, namespace or uid (it was never stored by the API server).
    #[error("the object has no {0}")]
    NotStored(&'static str),
}

/// The Pod and Service of one object.
#[derive(Debug, Clone, PartialEq)]
pub struct Member {
    /// The one Pod (restart `Never`).
    pub pod: Pod,
    /// The Service in front of it.
    pub service: Service,
}

/// The `env` volume's size limit: `unpacked` plus 10%, rounded up.
#[must_use]
pub fn env_limit(unpacked: u64) -> u64 {
    unpacked.saturating_add(unpacked.div_ceil(10))
}

/// Builds the Pod and the Service of `obj`; `conf` is the member's `--conf` arguments from
/// [`crate::settings::conf_args`], put after the operator's own.
///
/// # Errors
/// [`BuildError`]: a size or environment `platformd` would have refused, or an object never stored.
pub fn build(
    obj: &KrishivCompute,
    config: &OperatorConfig,
    conf: &[String],
) -> Result<Member, BuildError> {
    let spec = &obj.spec;
    let name = obj
        .metadata
        .name
        .clone()
        .ok_or(BuildError::NotStored("name"))?;
    let namespace = obj
        .metadata
        .namespace
        .clone()
        .ok_or(BuildError::NotStored("namespace"))?;
    let owner = obj
        .controller_owner_ref(&())
        .ok_or(BuildError::NotStored("uid"))?;
    let (engine_share, spill_bytes, env_bytes) = shares(spec)?;

    let mut labels: BTreeMap<String, String> = COPIED_LABELS
        .iter()
        .filter(|k| **k != MEMBER_LABEL)
        .filter_map(|k| {
            obj.metadata
                .labels
                .as_ref()
                .and_then(|l| l.get(*k))
                .map(|v| ((*k).to_owned(), v.clone()))
        })
        .collect();
    labels.insert(MEMBER_LABEL.to_owned(), spec.member_id.clone());
    labels.insert(COMPUTE_LABEL.to_owned(), name.clone());
    let selector: BTreeMap<String, String> = labels
        .iter()
        .filter(|(k, _)| [INSTALL_LABEL, MEMBER_LABEL, COMPUTE_LABEL].contains(&k.as_str()))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    let service_labels = labels.clone();
    if let Some(q) = &spec.queue_name {
        labels.insert(QUEUE_LABEL.to_owned(), q.clone());
    }

    let meta = |labels: BTreeMap<String, String>| ObjectMeta {
        name: Some(name.clone()),
        namespace: Some(namespace.clone()),
        labels: Some(labels),
        owner_references: Some(vec![owner.clone()]),
        ..ObjectMeta::default()
    };

    let mut volumes = vec![
        secret_volume("identity", &spec.trust.material_ref),
        secret_volume("member-token", &spec.trust.member_token_ref),
        secret_volume("collector-token", &spec.trust.collector_token_ref),
        Volume {
            name: "engine-config".to_owned(),
            config_map: Some(ConfigMapVolumeSource {
                name: spec.engine_config_ref.clone(),
                default_mode: Some(0o440),
                items: None::<Vec<KeyToPath>>,
                optional: Some(false),
            }),
            ..Volume::default()
        },
        empty_dir("spill", spill_bytes),
        empty_dir("groups", GROUPS_LIMIT),
        memory_dir("identity-staged"),
        memory_dir("member-token-staged"),
    ];
    let mut init_containers = vec![collector(config, spec), stage(config), renew(config)];
    let mut engine_mounts = vec![
        mount("identity-staged", paths::IDENTITY, true),
        mount("member-token-staged", paths::MEMBER_TOKEN, true),
        mount("engine-config", paths::ENGINE_CONFIG, true),
        mount("spill", paths::SPILL, false),
        mount("groups", paths::GROUPS, false),
    ];
    if let (Some(env), Some(bytes)) = (&spec.environment_ref, env_bytes) {
        volumes.push(empty_dir("env", bytes));
        engine_mounts.push(mount("env", paths::ENV, true));
        init_containers.push(Container {
            name: FETCH_CONTAINER.to_owned(),
            image: Some(config.operator_image().to_owned()),
            args: Some(vec!["fetch".to_owned()]),
            env: Some(vec![
                env_var("KRISHIV_ENV_LOCK_HASH", &env.lock_hash),
                env_var("KRISHIV_ENV_ARCHIVE_SHA256", &env.archive_sha256),
                env_var(
                    "KRISHIV_ENV_UNPACKED_BYTES",
                    &env.unpacked_bytes.to_string(),
                ),
                env_var(
                    "KRISHIV_ENV_MAX_ENTRIES",
                    &config.fetch_max_entries().to_string(),
                ),
                env_var("KRISHIV_ENV_DIR", paths::ENV),
                env_var("KRISHIV_MEMBER_TOKEN_DIR", paths::MEMBER_TOKEN),
            ]),
            volume_mounts: Some(vec![
                mount("member-token", paths::MEMBER_TOKEN, true),
                mount("env", paths::ENV, false),
            ]),
            resources: Some(resources(COLLECTOR)),
            security_context: Some(restricted()),
            ..Container::default()
        });
    }

    let engine = Container {
        name: "engine".to_owned(),
        image: Some(spec.image.clone()),
        args: Some(engine_args(conf)),
        env: Some(vec![
            env_var("TMPDIR", paths::SPILL),
            env_var("KRISHIV_SPARK_VERSION", &spec.spark_version),
        ]),
        ports: Some(vec![
            container_port("connect", CONNECT_PORT),
            container_port("admin", ADMIN_PORT),
        ]),
        readiness_probe: Some(Probe {
            http_get: Some(HTTPGetAction {
                path: Some(READY_PATH.to_owned()),
                port: IntOrString::String("admin".to_owned()),
                scheme: Some("HTTPS".to_owned()),
                ..HTTPGetAction::default()
            }),
            period_seconds: Some(5),
            failure_threshold: Some(1),
            ..Probe::default()
        }),
        volume_mounts: Some(engine_mounts),
        resources: Some(resources(engine_share)),
        security_context: Some(restricted()),
        ..Container::default()
    };

    let pod = Pod {
        metadata: meta(labels),
        spec: Some(PodSpec {
            restart_policy: Some("Never".to_owned()),
            termination_grace_period_seconds: Some(i64::from(spec.drain_grace_seconds)),
            automount_service_account_token: Some(false),
            enable_service_links: Some(false),
            security_context: Some(PodSecurityContext {
                run_as_non_root: Some(true),
                run_as_user: Some(RUN_AS),
                run_as_group: Some(RUN_AS),
                fs_group: Some(RUN_AS),
                seccomp_profile: Some(SeccompProfile {
                    type_: "RuntimeDefault".to_owned(),
                    localhost_profile: None,
                }),
                ..PodSecurityContext::default()
            }),
            init_containers: Some(init_containers),
            containers: vec![engine],
            volumes: Some(volumes),
            ..PodSpec::default()
        }),
        status: None,
    };
    let service = Service {
        metadata: meta(service_labels),
        spec: Some(ServiceSpec {
            type_: Some("ClusterIP".to_owned()),
            selector: Some(selector),
            ports: Some(vec![
                service_port("connect", CONNECT_PORT),
                service_port("admin", ADMIN_PORT),
            ]),
            ..ServiceSpec::default()
        }),
        status: None,
    };
    Ok(Member { pod, service })
}

/// The engine's share, the `spill` limit and the `env` limit.
fn shares(spec: &KrishivComputeSpec) -> Result<(Share, u64, Option<u64>), BuildError> {
    let s = &spec.size;
    if s.cpu_millis < 2 * COLLECTOR.cpu_millis {
        return Err(BuildError::SizeTooSmall("cpuMillis"));
    }
    if s.memory_bytes < 2 * COLLECTOR.memory_bytes {
        return Err(BuildError::SizeTooSmall("memoryBytes"));
    }
    if s.ephemeral_storage_bytes < 2 * COLLECTOR.ephemeral_bytes {
        return Err(BuildError::SizeTooSmall("ephemeralStorageBytes"));
    }
    let engine_ephemeral =
        s.ephemeral_storage_bytes - COLLECTOR.ephemeral_bytes - RENEW.ephemeral_bytes;
    let env_bytes = spec
        .environment_ref
        .as_ref()
        .map(|e| env_limit(e.unpacked_bytes));
    let spill = engine_ephemeral.saturating_sub(env_bytes.unwrap_or(0));
    if spill < s.ephemeral_storage_bytes.div_ceil(2) {
        return Err(BuildError::EnvironmentTooLarge {
            env_bytes: env_bytes.unwrap_or(0),
            spill_bytes: spill,
            ephemeral_bytes: s.ephemeral_storage_bytes,
        });
    }
    Ok((
        Share {
            cpu_millis: s.cpu_millis - COLLECTOR.cpu_millis - RENEW.cpu_millis,
            memory_bytes: s.memory_bytes - COLLECTOR.memory_bytes - RENEW.memory_bytes,
            ephemeral_bytes: engine_ephemeral,
        },
        spill,
        env_bytes,
    ))
}

/// The engine's arguments: the ports, the TLS files and the spill directory are the operator's; `conf` (the
/// member's settings from `engineConfigRef`) follows. Once the engine reads a settings directory the
/// mounted ConfigMap takes `conf`'s place.
fn engine_args(conf: &[String]) -> Vec<String> {
    let mut args: Vec<String> = ["server", "--host", "0.0.0.0", "--port"]
        .map(str::to_owned)
        .into();
    args.push(ADMIN_PORT.to_string());
    args.push("--connect-port".to_owned());
    args.push(CONNECT_PORT.to_string());
    for conf in [
        format!("krishiv.server.tls.certFile={}/cert.pem", paths::IDENTITY),
        format!("krishiv.server.tls.keyFile={}/key.pem", paths::IDENTITY),
        format!("krishiv.spill.dir={}", paths::SPILL),
    ] {
        args.push("--conf".to_owned());
        args.push(conf);
    }
    // Kubernetes expands `$(NAME)` in args from the container's environment; `$$` is a literal `$`.
    args.extend(conf.iter().map(|c| c.replace('$', "$$")));
    args
}

fn collector(config: &OperatorConfig, spec: &KrishivComputeSpec) -> Container {
    Container {
        name: "collector".to_owned(),
        image: Some(config.collector_image().to_owned()),
        // A native sidecar: it may restart; the engine container never does.
        restart_policy: Some("Always".to_owned()),
        env: Some(vec![
            env_var("KRISHIV_MEMBER_ID", &spec.member_id),
            env_var("KRISHIV_COLLECTOR_TOKEN_DIR", paths::COLLECTOR_TOKEN),
        ]),
        volume_mounts: Some(vec![mount("collector-token", paths::COLLECTOR_TOKEN, true)]),
        resources: Some(resources(COLLECTOR)),
        security_context: Some(restricted()),
        ..Container::default()
    }
}

fn stage(config: &OperatorConfig) -> Container {
    Container {
        name: STAGE_CONTAINER.to_owned(),
        image: Some(config.operator_image().to_owned()),
        args: Some(vec!["stage".to_owned()]),
        volume_mounts: Some(vec![
            mount("identity", paths::IDENTITY_SOURCE, true),
            mount("member-token", paths::MEMBER_TOKEN_SOURCE, true),
            mount("identity-staged", paths::IDENTITY, false),
            mount("member-token-staged", paths::MEMBER_TOKEN, false),
            mount("engine-config", paths::ENGINE_CONFIG, true),
            mount("groups", paths::GROUPS, false),
        ]),
        resources: Some(resources(COLLECTOR)),
        security_context: Some(restricted()),
        ..Container::default()
    }
}

/// The sidecar that keeps the engine's copy of the member token current.
fn renew(config: &OperatorConfig) -> Container {
    Container {
        name: RENEW_CONTAINER.to_owned(),
        image: Some(config.operator_image().to_owned()),
        args: Some(vec!["stage".to_owned(), "--renew".to_owned()]),
        restart_policy: Some("Always".to_owned()),
        volume_mounts: Some(vec![
            mount("member-token", paths::MEMBER_TOKEN_SOURCE, true),
            mount("member-token-staged", paths::MEMBER_TOKEN, false),
        ]),
        resources: Some(resources(RENEW)),
        security_context: Some(restricted()),
        ..Container::default()
    }
}

/// The `restricted` Pod Security level's container settings, and a read-only root filesystem.
fn restricted() -> SecurityContext {
    SecurityContext {
        allow_privilege_escalation: Some(false),
        privileged: Some(false),
        read_only_root_filesystem: Some(true),
        run_as_non_root: Some(true),
        capabilities: Some(Capabilities {
            drop: Some(vec!["ALL".to_owned()]),
            add: None,
        }),
        ..SecurityContext::default()
    }
}

fn resources(share: Share) -> ResourceRequirements {
    let q = BTreeMap::from([
        ("cpu".to_owned(), Quantity(format!("{}m", share.cpu_millis))),
        (
            "memory".to_owned(),
            Quantity(share.memory_bytes.to_string()),
        ),
        (
            "ephemeral-storage".to_owned(),
            Quantity(share.ephemeral_bytes.to_string()),
        ),
    ]);
    ResourceRequirements {
        limits: Some(q.clone()),
        requests: Some(q),
        ..ResourceRequirements::default()
    }
}

fn secret_volume(name: &str, secret: &str) -> Volume {
    Volume {
        name: name.to_owned(),
        secret: Some(SecretVolumeSource {
            secret_name: Some(secret.to_owned()),
            default_mode: Some(0o440),
            optional: Some(false),
            items: None,
        }),
        ..Volume::default()
    }
}

fn empty_dir(name: &str, limit: u64) -> Volume {
    Volume {
        name: name.to_owned(),
        empty_dir: Some(EmptyDirVolumeSource {
            medium: None,
            size_limit: Some(Quantity(limit.to_string())),
        }),
        ..Volume::default()
    }
}

/// A volume in memory: what the stage writes never reaches the node's disk.
fn memory_dir(name: &str) -> Volume {
    Volume {
        name: name.to_owned(),
        empty_dir: Some(EmptyDirVolumeSource {
            medium: Some("Memory".to_owned()),
            size_limit: Some(Quantity(STAGED_BYTES.to_string())),
        }),
        ..Volume::default()
    }
}

fn mount(name: &str, path: &str, read_only: bool) -> VolumeMount {
    VolumeMount {
        name: name.to_owned(),
        mount_path: path.to_owned(),
        read_only: Some(read_only),
        ..VolumeMount::default()
    }
}

fn env_var(name: &str, value: &str) -> EnvVar {
    EnvVar {
        name: name.to_owned(),
        value: Some(value.to_owned()),
        value_from: None,
    }
}

fn container_port(name: &str, port: u16) -> ContainerPort {
    ContainerPort {
        name: Some(name.to_owned()),
        container_port: i32::from(port),
        protocol: Some("TCP".to_owned()),
        ..ContainerPort::default()
    }
}

fn service_port(name: &str, port: u16) -> ServicePort {
    ServicePort {
        name: Some(name.to_owned()),
        port: i32::from(port),
        target_port: Some(IntOrString::String(name.to_owned())),
        protocol: Some("TCP".to_owned()),
        ..ServicePort::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use krishiv_platform_compute_kubernetes::crd::{EnvironmentRef, Size, TrustRefs};

    const CONFIG: &str = r#"
[operator]
install_id = "inst-1"
namespace = "krishiv-computes"
image_prefixes = ["ghcr.io/krishiv-ai/"]
operator_image = "ghcr.io/krishiv-ai/operator:1"
collector_image = "ghcr.io/krishiv-ai/collector:1"
engine_min_version = "0.4.0"
fetch_max_entries = 1000
"#;
    const GIB: u64 = 1 << 30;

    fn config() -> Result<OperatorConfig, String> {
        OperatorConfig::parse(CONFIG).map_err(|e| e.to_string())
    }

    fn object(environment: Option<u64>, queue: Option<&str>) -> KrishivCompute {
        let mut obj = KrishivCompute::new(
            "m-abc",
            KrishivComputeSpec {
                member_id: "mem_1".to_owned(),
                image: "ghcr.io/krishiv-ai/krishiv:0.4.0@sha256:00".to_owned(),
                spark_version: "4.2".to_owned(),
                workers: 0,
                managed_by: None,
                size: Size {
                    cpu_millis: 4000,
                    memory_bytes: 16 * GIB,
                    ephemeral_storage_bytes: 100 * GIB,
                },
                engine_config_ref: "m-abc-cfg".to_owned(),
                trust: TrustRefs {
                    material_ref: "m-abc-trust".to_owned(),
                    member_token_ref: "m-abc-tok".to_owned(),
                    collector_token_ref: "m-abc-coltok".to_owned(),
                },
                environment_ref: environment.map(|unpacked_bytes| EnvironmentRef {
                    lock_hash: "lh".to_owned(),
                    archive_sha256: "ah".to_owned(),
                    unpacked_bytes,
                }),
                drain_grace_seconds: 300,
                suspend: false,
                suspend_reason: None,
                queue_name: queue.map(str::to_owned),
            },
        );
        obj.metadata.namespace = Some("krishiv-computes".to_owned());
        obj.metadata.uid = Some("uid-1".to_owned());
        obj.metadata.labels = Some(BTreeMap::from([
            (INSTALL_LABEL.to_owned(), "inst-1".to_owned()),
            (MEMBER_LABEL.to_owned(), "mem_1".to_owned()),
            ("krishiv.ai/org".to_owned(), "org_1".to_owned()),
            ("krishiv.ai/owner".to_owned(), "owner_1".to_owned()),
            ("unrelated".to_owned(), "x".to_owned()),
        ]));
        obj
    }

    fn built(obj: &KrishivCompute) -> Result<Member, String> {
        build(obj, &config()?, &[]).map_err(|e| e.to_string())
    }

    fn pod_spec(m: &Member) -> PodSpec {
        m.pod.spec.clone().unwrap_or_default()
    }

    fn quantity(r: Option<&ResourceRequirements>, which: &str, key: &str) -> u64 {
        let map = r.and_then(|r| {
            if which == "limits" {
                r.limits.as_ref()
            } else {
                r.requests.as_ref()
            }
        });
        let v = map
            .and_then(|m| m.get(key))
            .map(|q| q.0.clone())
            .unwrap_or_default();
        v.strip_suffix('m').unwrap_or(&v).parse().unwrap_or(0)
    }

    fn volume_limit(spec: &PodSpec, name: &str) -> Option<u64> {
        spec.volumes
            .iter()
            .flatten()
            .find(|v| v.name == name)
            .and_then(|v| v.empty_dir.as_ref())
            .and_then(|e| e.size_limit.as_ref())
            .and_then(|q| q.0.parse().ok())
    }

    fn mounts(c: &Container) -> Vec<String> {
        c.volume_mounts
            .iter()
            .flatten()
            .map(|m| m.name.clone())
            .collect()
    }

    #[test]
    fn one_pod_restart_never_owned_by_the_object_with_its_grace() -> Result<(), String> {
        let m = built(&object(None, None))?;
        let spec = pod_spec(&m);
        assert_eq!(spec.restart_policy.as_deref(), Some("Never"));
        assert_eq!(spec.termination_grace_period_seconds, Some(300));
        assert_eq!(spec.automount_service_account_token, Some(false));
        let owners = m.pod.metadata.owner_references.clone().unwrap_or_default();
        assert_eq!(owners.len(), 1);
        assert_eq!(owners[0].uid, "uid-1");
        assert_eq!(owners[0].kind, "KrishivCompute");
        assert_eq!(owners[0].controller, Some(true));
        assert_eq!(m.pod.metadata.name.as_deref(), Some("m-abc"));
        assert_eq!(m.service.metadata.name.as_deref(), Some("m-abc"));
        assert_eq!(spec.containers.len(), 1);
        assert_eq!(spec.containers[0].restart_policy, None);
        Ok(())
    }

    #[test]
    fn the_pod_sum_is_the_size_exactly_and_requests_equal_limits() -> Result<(), String> {
        for env in [None, Some(4 * GIB)] {
            let m = built(&object(env, None))?;
            let spec = pod_spec(&m);
            // The fetch init container ends before the engine starts: it counts as max(init, rest), not in the sum.
            let running: Vec<&Container> = spec
                .containers
                .iter()
                .chain(
                    spec.init_containers
                        .iter()
                        .flatten()
                        .filter(|c| c.name != "fetch" && c.name != "stage"),
                )
                .collect();
            for (key, want) in [
                ("cpu", 4000),
                ("memory", 16 * GIB),
                ("ephemeral-storage", 100 * GIB),
            ] {
                let sum: u64 = running
                    .iter()
                    .map(|c| quantity(c.resources.as_ref(), "limits", key))
                    .sum();
                assert_eq!(sum, want, "{key} with environment {env:?}");
                // While fetch runs the sidecars before it run too: that peak stays within the size.
                if env.is_some() {
                    let peak: u64 = spec
                        .init_containers
                        .iter()
                        .flatten()
                        .map(|c| quantity(c.resources.as_ref(), "limits", key))
                        .sum();
                    let fetch = spec
                        .init_containers
                        .iter()
                        .flatten()
                        .find(|c| c.name == "fetch")
                        .map(|c| quantity(c.resources.as_ref(), "limits", key));
                    assert!(
                        fetch.is_some_and(|f| f > 0) && peak <= want,
                        "{key} at fetch"
                    );
                }
                for c in spec
                    .containers
                    .iter()
                    .chain(spec.init_containers.iter().flatten())
                {
                    assert_eq!(
                        quantity(c.resources.as_ref(), "limits", key),
                        quantity(c.resources.as_ref(), "requests", key),
                        "{} {key}",
                        c.name
                    );
                }
            }
        }
        Ok(())
    }

    #[test]
    fn spill_and_env_volumes_share_the_ephemeral_size() -> Result<(), String> {
        let spec = pod_spec(&built(&object(None, None))?);
        assert_eq!(
            volume_limit(&spec, "spill"),
            Some(100 * GIB - (256 << 20) - (16 << 20))
        );
        assert_eq!(volume_limit(&spec, "env"), None);
        let spec = pod_spec(&built(&object(Some(10 * GIB), None))?);
        assert_eq!(volume_limit(&spec, "env"), Some(11 * GIB));
        assert_eq!(
            volume_limit(&spec, "spill"),
            Some(100 * GIB - 11 * GIB - (256 << 20) - (16 << 20))
        );
        assert_eq!(env_limit(10), 11);
        assert_eq!(env_limit(11), 13);
        Ok(())
    }

    #[test]
    fn each_secret_is_mounted_only_where_it_belongs_and_never_by_sub_path() -> Result<(), String> {
        let spec = pod_spec(&built(&object(Some(GIB), None))?);
        let by_name = |n: &str| {
            spec.containers
                .iter()
                .chain(spec.init_containers.iter().flatten())
                .find(|c| c.name == n)
                .cloned()
                .unwrap_or_default()
        };
        assert_eq!(
            mounts(&by_name("engine")),
            [
                "identity-staged",
                "member-token-staged",
                "engine-config",
                "spill",
                "groups",
                "env"
            ]
        );
        assert_eq!(
            mounts(&by_name("stage")),
            [
                "identity",
                "member-token",
                "identity-staged",
                "member-token-staged",
                "engine-config",
                "groups"
            ]
        );
        assert_eq!(by_name("stage").args, Some(vec!["stage".to_owned()]));
        let renew = by_name("token-renew");
        assert_eq!(mounts(&renew), ["member-token", "member-token-staged"]);
        assert_eq!(renew.restart_policy.as_deref(), Some("Always"));
        for name in ["identity-staged", "member-token-staged"] {
            let medium = spec
                .volumes
                .iter()
                .flatten()
                .find(|v| v.name == name)
                .and_then(|v| v.empty_dir.as_ref())
                .and_then(|e| e.medium.as_deref());
            assert_eq!(medium, Some("Memory"), "{name}");
        }
        assert_eq!(mounts(&by_name("collector")), ["collector-token"]);
        assert_eq!(mounts(&by_name("fetch")), ["member-token", "env"]);
        let init: Vec<String> = spec
            .init_containers
            .iter()
            .flatten()
            .map(|c| c.name.clone())
            .collect();
        assert_eq!(init, ["collector", "stage", "token-renew", "fetch"]);
        assert_eq!(
            by_name("collector").restart_policy.as_deref(),
            Some("Always")
        );
        let fetch = by_name("fetch");
        assert_eq!(
            fetch.image.as_deref(),
            Some("ghcr.io/krishiv-ai/operator:1")
        );
        assert_eq!(fetch.args, Some(vec!["fetch".to_owned()]));
        let env: BTreeMap<String, String> = fetch
            .env
            .iter()
            .flatten()
            .map(|e| (e.name.clone(), e.value.clone().unwrap_or_default()))
            .collect();
        assert_eq!(
            env.get("KRISHIV_ENV_UNPACKED_BYTES").map(String::as_str),
            Some("1073741824")
        );
        assert_eq!(
            env.get("KRISHIV_ENV_MAX_ENTRIES").map(String::as_str),
            Some("1000")
        );
        for c in spec
            .containers
            .iter()
            .chain(spec.init_containers.iter().flatten())
        {
            for vm in c.volume_mounts.iter().flatten() {
                assert!(
                    vm.sub_path.is_none() && vm.sub_path_expr.is_none(),
                    "{}",
                    c.name
                );
                let writable = matches!(
                    (c.name.as_str(), vm.name.as_str()),
                    ("engine", "spill" | "groups")
                        | ("stage", "groups")
                        | ("fetch", "env")
                        | ("stage", "identity-staged" | "member-token-staged")
                        | ("token-renew", "member-token-staged")
                );
                assert_eq!(vm.read_only, Some(!writable), "{} {}", c.name, vm.name);
            }
            let sc = c.security_context.clone().unwrap_or_default();
            assert_eq!(sc.allow_privilege_escalation, Some(false), "{}", c.name);
            assert_eq!(sc.read_only_root_filesystem, Some(true), "{}", c.name);
            assert_eq!(
                sc.capabilities.and_then(|c| c.drop),
                Some(vec!["ALL".to_owned()])
            );
        }
        let secrets: Vec<String> = spec
            .volumes
            .iter()
            .flatten()
            .filter_map(|v| v.secret.as_ref().and_then(|s| s.secret_name.clone()))
            .collect();
        assert_eq!(secrets, ["m-abc-trust", "m-abc-tok", "m-abc-coltok"]);
        Ok(())
    }

    #[test]
    fn labels_queue_and_service_selector() -> Result<(), String> {
        let m = built(&object(None, Some("team-a")))?;
        let labels = m.pod.metadata.labels.clone().unwrap_or_default();
        assert_eq!(labels.get(QUEUE_LABEL).map(String::as_str), Some("team-a"));
        assert_eq!(
            labels.get("krishiv.ai/org").map(String::as_str),
            Some("org_1")
        );
        assert_eq!(
            labels.get("krishiv.ai/owner").map(String::as_str),
            Some("owner_1")
        );
        assert!(!labels.contains_key("unrelated"));
        let svc_labels = m.service.metadata.labels.clone().unwrap_or_default();
        assert!(!svc_labels.contains_key(QUEUE_LABEL));
        let svc = m.service.spec.clone().unwrap_or_default();
        let selector = svc.selector.unwrap_or_default();
        assert_eq!(selector.len(), 3);
        assert_eq!(
            selector.get(COMPUTE_LABEL).map(String::as_str),
            Some("m-abc")
        );
        assert_eq!(
            selector.get(MEMBER_LABEL).map(String::as_str),
            Some("mem_1")
        );
        assert_eq!(
            selector.get(INSTALL_LABEL).map(String::as_str),
            Some("inst-1")
        );
        let ports: Vec<i32> = svc.ports.iter().flatten().map(|p| p.port).collect();
        assert_eq!(ports, [15002, 4040]);
        let none = built(&object(None, None))?;
        assert!(
            !none
                .pod
                .metadata
                .labels
                .unwrap_or_default()
                .contains_key(QUEUE_LABEL)
        );
        Ok(())
    }

    #[test]
    fn the_engine_is_probed_on_its_admin_port_and_spills_into_its_volume() -> Result<(), String> {
        let spec = pod_spec(&built(&object(None, None))?);
        let engine = &spec.containers[0];
        let probe = engine
            .readiness_probe
            .clone()
            .and_then(|p| p.http_get)
            .unwrap_or_default();
        assert_eq!(probe.path.as_deref(), Some(READY_PATH));
        assert_eq!(probe.port, IntOrString::String("admin".to_owned()));
        assert_eq!(probe.scheme.as_deref(), Some("HTTPS"));
        let args = engine.args.clone().unwrap_or_default().join(" ");
        assert!(args.contains("--port 4040 --connect-port 15002"), "{args}");
        assert!(
            args.contains("krishiv.spill.dir=/var/run/krishiv/spill"),
            "{args}"
        );
        assert_eq!(
            engine.image.as_deref(),
            Some("ghcr.io/krishiv-ai/krishiv:0.4.0@sha256:00")
        );
        Ok(())
    }

    #[test]
    fn the_members_settings_follow_the_operators_own() -> Result<(), String> {
        let conf = ["--conf".to_owned(), "krishiv.a=b".to_owned()];
        let m = build(&object(None, None), &config()?, &conf).map_err(|e| e.to_string())?;
        let args = pod_spec(&m).containers[0].args.clone().unwrap_or_default();
        assert_eq!(args[args.len() - 2..], conf);
        let spill = args
            .iter()
            .position(|a| a.starts_with("krishiv.spill.dir="));
        assert!(spill.is_some_and(|i| i < args.len() - 2), "{args:?}");
        Ok(())
    }

    #[test]
    fn the_member_label_and_selector_are_spec_member_id() -> Result<(), String> {
        let mut obj = object(None, None);
        if let Some(l) = obj.metadata.labels.as_mut() {
            l.insert(MEMBER_LABEL.to_owned(), "mem_other".to_owned());
        }
        let m = built(&obj)?;
        for labels in [
            m.pod.metadata.labels.clone(),
            m.service.metadata.labels.clone(),
            m.service.spec.clone().and_then(|s| s.selector),
        ] {
            assert_eq!(
                labels
                    .unwrap_or_default()
                    .get(MEMBER_LABEL)
                    .map(String::as_str),
                Some("mem_1")
            );
        }
        Ok(())
    }

    #[test]
    fn sizes_and_environments_platformd_refuses_build_no_pod() -> Result<(), String> {
        let mut small = object(None, None);
        small.spec.size.cpu_millis = 199;
        assert_eq!(
            build(&small, &config()?, &[]),
            Err(BuildError::SizeTooSmall("cpuMillis"))
        );
        let mut small = object(None, None);
        small.spec.size.memory_bytes = 255 << 20;
        assert_eq!(
            build(&small, &config()?, &[]),
            Err(BuildError::SizeTooSmall("memoryBytes"))
        );
        let mut small = object(None, None);
        small.spec.size.ephemeral_storage_bytes = 511 << 20;
        assert_eq!(
            build(&small, &config()?, &[]),
            Err(BuildError::SizeTooSmall("ephemeralStorageBytes"))
        );
        // 45 GiB + 10% = 49.5 GiB: spill keeps 50.25 GiB of 100, just over half; 46 GiB leaves 49.15 GiB.
        assert!(build(&object(Some(45 * GIB), None), &config()?, &[]).is_ok());
        assert!(matches!(
            build(&object(Some(46 * GIB), None), &config()?, &[]),
            Err(BuildError::EnvironmentTooLarge { .. })
        ));
        let mut unstored = object(None, None);
        unstored.metadata.uid = None;
        assert_eq!(
            build(&unstored, &config()?, &[]),
            Err(BuildError::NotStored("uid"))
        );
        let mut unstored = object(None, None);
        unstored.metadata.namespace = None;
        assert_eq!(
            build(&unstored, &config()?, &[]),
            Err(BuildError::NotStored("namespace"))
        );
        Ok(())
    }
}
