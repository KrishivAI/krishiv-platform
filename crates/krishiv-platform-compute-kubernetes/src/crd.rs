// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! The `KrishivCompute` kind, `compute.krishiv.ai/v1alpha1` (TA2.5): one object per member.
//!
//! `platformd` writes only `spec` (server-side apply, field manager [`FIELD_MANAGER`]); the operator writes only
//! `status` (TA2.4 rules 1 and 2). The shape is the one of #190's design note ("Shapes", revised 2026-12-12 for
//! the design review of b5dae41f4); the finding each field answers is named in its doc.
//!
//! Inside `v1alpha1` changes are additive only (TA2.6). Values the operator writes that a reader of an older
//! release may not know (`status.phase`, `status.reason`) are kept as text here and read through [`Phase::parse`],
//! which maps an unknown word to [`Phase::Unknown`] (TA4a.3's open value), never to an error.

use k8s_openapi::apimachinery::pkg::apis::meta::v1::{Condition, Time};
use kube::CustomResource;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// The API group of the kind.
pub const GROUP: &str = "compute.krishiv.ai";
/// The one served version (TA2.6: no conversion webhook, ever).
pub const VERSION: &str = "v1alpha1";
/// The field manager of `platformd`'s server-side applies (TA2.4 rule 1).
pub const FIELD_MANAGER: &str = "platformd";
/// The label naming the install an object belongs to (TA4.11 id as the value). An operator watches only its own
/// install's objects, so two installs in one namespace never reconcile each other's (#190, F11).
pub const INSTALL_LABEL: &str = "krishiv.ai/install";
/// The CRD's annotation with its [`CRD_REVISION`]; the CRD chart refuses to replace a CRD with one of a lower
/// revision, so two installs on different releases share the newest (TA2.6 additive rule; #190, F11).
pub const CRD_REVISION_ANNOTATION: &str = "krishiv.ai/crd-revision";
/// The schema's revision: raised by one with every change to the generated CRD (the committed file's diff shows
/// both). Inside `v1alpha1` every revision only adds to the one before (TA2.6).
pub const CRD_REVISION: u32 = 1;

/// What `platformd` asks for one member. Every field is a projection of Postgres (TA2.4 rule 1).
#[derive(CustomResource, Serialize, Deserialize, Clone, Debug, PartialEq, Eq, JsonSchema)]
#[kube(
    group = "compute.krishiv.ai",
    version = "v1alpha1",
    kind = "KrishivCompute",
    plural = "krishivcomputes",
    shortname = "kc",
    namespaced,
    status = "KrishivComputeStatus",
    printcolumn = r#"{"name":"Phase","type":"string","jsonPath":".status.phase"}"#,
    printcolumn = r#"{"name":"Reason","type":"string","jsonPath":".status.reason"}"#,
    printcolumn = r#"{"name":"Age","type":"date","jsonPath":".metadata.creationTimestamp"}"#
)]
#[serde(rename_all = "camelCase")]
pub struct KrishivComputeSpec {
    /// The member's id (TA4.11 form), also the `krishiv.ai/member` label.
    pub member_id: String,
    /// The engine image as `<repository>:<version>@sha256:<digest>`: `platformd` writes the pair from its own image
    /// table, the digest pins the bytes and the tag names the engine version the operator checks. The operator admits
    /// it only from its own allow-list (TA2.4 rule 3).
    pub image: String,
    /// The Spark version the member serves (`MemberSpec::spark_version`; review F1).
    pub spark_version: String,
    /// Worker members beside this one: `0` until engine P5 (review F1).
    #[schemars(range(max = 0), extend("format" = "int64"))]
    pub workers: u32,
    /// Reserved for K10; never set by this release (review F1).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(max = 0))]
    pub managed_by: Option<String>,
    /// Requests, equal to limits (K3).
    pub size: Size,
    /// The ConfigMap with the engine's settings. It holds one `data` key, `engine.conf`, whose value is the
    /// settings, one `KEY=VALUE` per line: a setting is never a ConfigMap key of its own, since the API server
    /// allows only letters, digits, `-`, `_` and `.` there and the trust settings name `spiffe://` principals
    /// (review 92643b700 finding 2). No secret: settings name the paths of the mounted Secrets.
    pub engine_config_ref: String,
    /// The Secrets of the member's trust material, by container (§6.8; review F3).
    pub trust: TrustRefs,
    /// The Python environment (§8.4; review F8, delta D4); absent for none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub environment_ref: Option<EnvironmentRef>,
    /// The grace the operator gives the Pod's delete once `suspend` is set (review F12).
    #[schemars(range(min = 1, max = 86_400), extend("format" = "int64"))]
    pub drain_grace_seconds: u32,
    /// The member is to end (K6); never cleared again: the next start is a new object (§3.1).
    #[serde(default)]
    pub suspend: bool,
    /// Why `suspend` was set (`Spec`, `IdleStop`, `QueueEviction`, `Quota`; §3.1).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suspend_reason: Option<String>,
    /// The Kueue local queue, when Kueue is present (K1, K9).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub queue_name: Option<String>,
}

/// A member's size as exact quantities (K3; review F2). Requests and limits are both these values.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Size {
    /// CPU in thousandths of a core. The maximum is the Rust type's: a larger value is refused by the API server,
    /// never stored where no operator can read it.
    #[schemars(range(min = 1, max = 4_294_967_295_u32), extend("format" = "int64"))]
    pub cpu_millis: u32,
    /// Memory in bytes.
    #[schemars(range(min = 1), extend("format" = "int64"))]
    pub memory_bytes: u64,
    /// Ephemeral storage in bytes, from the size's `local_disk_bytes`: also the spill volume's size limit.
    #[schemars(range(min = 1), extend("format" = "int64"))]
    pub ephemeral_storage_bytes: u64,
}

/// A built Python environment, as `platformd`'s `environments` row records it (delta D4 a, D3).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct EnvironmentRef {
    /// The environment id: sha-256 of `uv.lock`, interpreter and platform.
    pub lock_hash: String,
    /// The archive's sha-256: the fetch checks the archive against this value, never one stored beside it.
    pub archive_sha256: String,
    /// The unpacked size; the `env` volume's size limit is this plus 10%.
    #[schemars(range(min = 1), extend("format" = "int64"))]
    pub unpacked_bytes: u64,
}

/// The three Secrets of §6.8 on `kubernetes`, named so each container mounts only its own (review F3).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct TrustRefs {
    /// TLS certificate and key, the verification keys and `client-ca.pem`: the engine container only.
    pub material_ref: String,
    /// The member's compute-internal token: the engine container only.
    pub member_token_ref: String,
    /// The collector's token: the collector container only.
    pub collector_token_ref: String,
}

/// What the operator saw. Written by the operator only (TA2.4 rule 1); filled from the first pass.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KrishivComputeStatus {
    /// The `metadata.generation` this status was written for; `platformd` reads a status only when it equals the
    /// generation of its own last apply (review F12).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_generation: Option<i64>,
    /// One word of [`Phase`]; read it with [`Phase::parse`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phase: Option<String>,
    /// K7's reason word for the phase.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// `SpecAccepted`, `PodCreated`, `Admitted`, `Ready` (see [`condition`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub conditions: Vec<Condition>,
    /// When `Ready` first became true.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ready_at: Option<Time>,
    /// When Kueue admitted the member (X2's queue wait).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub admitted_at: Option<Time>,
    /// When the engine container ended, or when the operator saw the Pod gone (an upper bound).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<Time>,
    /// The engine container's exit code, when it ended by itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    /// `host:port` of the engine inside the cluster (the Service).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub address: Option<String>,
    /// `{spark_connect, flight_sql}` a client outside the cell can reach, when any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_endpoints: Option<ClientEndpoints>,
}

/// The member's client endpoints (`compute_members.client_endpoints`).
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ClientEndpoints {
    /// Spark Connect, `host:port`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spark_connect: Option<String>,
    /// Flight SQL, `host:port`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flight_sql: Option<String>,
}

/// The closed list of `status.phase` words (review F6), plus the reader's open value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    /// The object is accepted; no Pod yet.
    Pending,
    /// The Pod waits for Kueue's admission (member state `queued`).
    Queued,
    /// The Pod is admitted and starting; `Ready` is not true yet.
    Starting,
    /// `Ready` is true.
    Running,
    /// The Pod ended or is gone; it is never made again for this object.
    Exited,
    /// The operator refused the object (`SpecAccepted` false): no Pod was made.
    Refused,
    /// A word this release does not know (an operator of a later release wrote it).
    Unknown,
}

impl Phase {
    /// Every phase the operator writes, in the order of a member's life.
    pub const WRITTEN: [Self; 6] = [
        Self::Pending,
        Self::Queued,
        Self::Starting,
        Self::Running,
        Self::Exited,
        Self::Refused,
    ];

    /// The word in `status.phase`; `None` for [`Phase::Unknown`], which is never written.
    #[must_use]
    pub fn as_str(self) -> Option<&'static str> {
        Some(match self {
            Self::Pending => "Pending",
            Self::Queued => "Queued",
            Self::Starting => "Starting",
            Self::Running => "Running",
            Self::Exited => "Exited",
            Self::Refused => "Refused",
            Self::Unknown => return None,
        })
    }

    /// Reads a `status.phase` word; an unknown word is [`Phase::Unknown`] (TA4a.3).
    #[must_use]
    pub fn parse(word: &str) -> Self {
        Self::WRITTEN
            .into_iter()
            .find(|p| p.as_str() == Some(word))
            .unwrap_or(Self::Unknown)
    }
}

/// The condition types of `status.conditions` (review F6).
pub mod condition {
    /// False when the operator refused the object (an image off its list, a field it does not take).
    pub const SPEC_ACCEPTED: &str = "SpecAccepted";
    /// True once the one Pod of this object was asked for; set before the create (review F5).
    pub const POD_CREATED: &str = "PodCreated";
    /// Kueue admitted the Pod.
    pub const ADMITTED: &str = "Admitted";
    /// The server can plan a query (K4); never faked.
    pub const READY: &str = "Ready";
}

/// K7's reason words the operator writes in `status.reason` and in its Kubernetes events (review F6).
pub mod reason {
    /// Waiting for Kueue's admission.
    pub const QUEUED: &str = "Queued";
    /// Kueue admitted the Pod.
    pub const ADMITTED: &str = "Admitted";
    /// Kueue evicted the admitted workload.
    pub const QUEUE_EVICTION: &str = "QueueEviction";
    /// The cluster's quota suspended the member.
    pub const QUOTA: &str = "Quota";
    /// The kubelet or a drain evicted the Pod.
    pub const EVICTED: &str = "Evicted";
    /// The Pod was deleted by someone other than the operator.
    pub const POD_DELETED: &str = "PodDeleted";
    /// The engine container ended.
    pub const ENGINE_EXITED: &str = "EngineExited";
    /// The image is not on the operator's allow-list (TA2.4 rule 3).
    pub const IMAGE_NOT_ALLOWED: &str = "ImageNotAllowed";
    /// A Pod security level, an admission policy or validation refused the Pod's create (delta D1 b).
    pub const POD_REJECTED: &str = "PodRejected";
    /// A Pod of the object's name with another owner exists (delta D1 b).
    pub const POD_NAME_TAKEN: &str = "PodNameTaken";
    /// The create's answer was lost and no Pod is there; never created again (delta D1 b).
    pub const POD_CREATE_LOST: &str = "PodCreateLost";
    /// A Pod with a queue label came back without Kueue's admission gate (delta D6).
    pub const QUEUE_NOT_MANAGED: &str = "QueueNotManaged";
    /// `spec.suspend` was set and the Pod is gone: the stop `platformd` asked for (F12).
    pub const SUSPENDED: &str = "Suspended";
    /// The fetched environment archive did not match `archiveSha256` (delta D4).
    pub const ENVIRONMENT_MISMATCH: &str = "EnvironmentMismatch";
    /// The environment unpacked past `unpackedBytes` or the fetch's entry count (delta 03272f025 P2 2).
    pub const ENVIRONMENT_OVER_SIZE: &str = "EnvironmentOverSize";
    /// The environment archive holds an entry the fetch refuses (a hard link, a device, a path outside its
    /// directory; delta 03272f025 P2 2).
    pub const ENVIRONMENT_INVALID: &str = "EnvironmentInvalid";
    /// The fetch init container failed for another cause (the read URL, the network, the volume).
    pub const ENVIRONMENT_FETCH_FAILED: &str = "EnvironmentFetchFailed";
    /// The size is under twice the collector's share in some dimension (a hand-written or stale object).
    pub const SIZE_TOO_SMALL: &str = "SizeTooSmall";
    /// The environment leaves less than half of `ephemeralStorageBytes` for spill.
    pub const ENVIRONMENT_TOO_LARGE: &str = "EnvironmentTooLarge";
    /// The `krishiv.ai/member` label is missing or differs from `spec.memberId` (review d755a152 F3).
    pub const MEMBER_LABEL_MISMATCH: &str = "MemberLabelMismatch";
    /// The `engineConfigRef` ConfigMap is missing or cannot be read (delta 03272f025 P2 3).
    pub const ENGINE_CONFIG_MISSING: &str = "EngineConfigMissing";
    /// A setting cannot be passed to the engine, or a trust setting is absent (delta 03272f025 P2 3).
    pub const ENGINE_CONFIG_INVALID: &str = "EngineConfigInvalid";
    /// The image's engine is older than the operator's `engine_min_version`, or its reference has no version tag
    /// (delta 03272f025 P2 3; review d755a152 F6).
    pub const ENGINE_TOO_OLD: &str = "EngineTooOld";
}

#[cfg(test)]
mod tests {
    use super::*;
    use kube::CustomResourceExt;
    use kube::Resource;

    fn spec() -> KrishivComputeSpec {
        KrishivComputeSpec {
            member_id: "mem_0000000000000000000000000".to_owned(),
            image: "registry.example/krishiv@sha256:00".to_owned(),
            spark_version: "4.2".to_owned(),
            workers: 0,
            managed_by: None,
            size: Size {
                cpu_millis: 4000,
                memory_bytes: 16 << 30,
                ephemeral_storage_bytes: 100 << 30,
            },
            engine_config_ref: "m-x-cfg".to_owned(),
            trust: TrustRefs {
                material_ref: "m-x-trust".to_owned(),
                member_token_ref: "m-x-tok".to_owned(),
                collector_token_ref: "m-x-coltok".to_owned(),
            },
            environment_ref: None,
            drain_grace_seconds: 300,
            suspend: false,
            suspend_reason: None,
            queue_name: None,
        }
    }

    #[test]
    fn the_kind_is_the_one_of_ta2_5() {
        assert_eq!(KrishivCompute::group(&()), GROUP);
        assert_eq!(KrishivCompute::version(&()), VERSION);
        assert_eq!(KrishivCompute::kind(&()), "KrishivCompute");
        assert_eq!(KrishivCompute::plural(&()), "krishivcomputes");
    }

    #[test]
    fn spec_fields_are_camel_case_and_absent_options_are_left_out() {
        let v = serde_json::to_value(spec()).unwrap_or_default();
        let keys: Vec<&str> = v
            .as_object()
            .map(|o| o.keys().map(String::as_str).collect())
            .unwrap_or_default();
        for k in [
            "memberId",
            "image",
            "sparkVersion",
            "workers",
            "size",
            "engineConfigRef",
            "trust",
            "drainGraceSeconds",
            "suspend",
        ] {
            assert!(keys.contains(&k), "{k} missing from {keys:?}");
        }
        for k in ["managedBy", "environmentRef", "suspendReason", "queueName"] {
            assert!(!keys.contains(&k), "{k} written while absent");
        }
        assert_eq!(v["size"]["ephemeralStorageBytes"], 100_u64 << 30);
        assert_eq!(v["trust"]["collectorTokenRef"], "m-x-coltok");
    }

    #[test]
    fn the_schema_bounds_workers_managed_by_the_grace_and_cpu() {
        let crd = serde_json::to_value(KrishivCompute::crd()).unwrap_or_default();
        let spec = &crd["spec"]["versions"][0]["schema"]["openAPIV3Schema"]["properties"]["spec"]["properties"];
        assert_eq!(spec["workers"]["maximum"], 0.0);
        assert_eq!(spec["managedBy"]["maxLength"], 0);
        assert_eq!(spec["drainGraceSeconds"]["minimum"], 1.0);
        assert_eq!(spec["drainGraceSeconds"]["maximum"], 86_400.0);
        // Every integer the operator reads as u32 is bounded at u32's maximum or below, so the API server refuses
        // a value no operator could read (review d755a152 F5).
        let size = &spec["size"]["properties"];
        assert_eq!(size["cpuMillis"]["maximum"], f64::from(u32::MAX));
        assert_eq!(size["cpuMillis"]["minimum"], 1.0);
        assert_eq!(
            crd["spec"]["versions"][0]["subresources"]["status"],
            serde_json::json!({})
        );
        assert_eq!(crd["spec"]["scope"], "Namespaced");
    }

    #[test]
    fn a_phase_word_round_trips_and_an_unknown_one_is_open() {
        for p in Phase::WRITTEN {
            let w = p.as_str().unwrap_or_default();
            assert_eq!(Phase::parse(w), p);
        }
        assert_eq!(Phase::parse("Hibernating"), Phase::Unknown);
        assert_eq!(Phase::Unknown.as_str(), None);
    }
}
