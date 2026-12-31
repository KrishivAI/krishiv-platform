// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The engine's `KrishivCluster` resource (`cluster.krishiv.ai/v1alpha1`) as `platformd` writes and reads it.
//!
//! The engine owns the kind and its definition; these types are only the part used here. `platformd` never installs
//! the definition, and a status field this release does not know is ignored.
//!
//! **A member is one run of the server.** The engine's operator starts a server that ended again, in the same Pod.
//! Every session of the run before is lost then, so the first end in `status.lastEnd` ends the member ([`life`]),
//! whatever runs now, and the computes pass removes it and makes a new member. An ended member that is not
//! suspended may therefore still hold a running server: a stop must write `suspend` for it too, and is complete only
//! when [`stopped`] says so.
//!
//! A run lost with its node is such an end too, without an exit code. A planned end (a suspend) also sets `lastEnd`.

use std::collections::BTreeMap;

pub use k8s_openapi::api::core::v1::Toleration;
use k8s_openapi::apimachinery::pkg::apis::meta::v1::{Condition, Time};
use kube::CustomResource;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// The admin port of the engine's Service (`/readyz`, the identity report).
pub const ADMIN_PORT: u16 = 8080;
/// The API group of `KrishivCluster` (the derive below takes a literal).
pub const GROUP: &str = "cluster.krishiv.ai";
/// The `krishiv.ai/crd-revision` of the `KrishivCluster` definition this module writes for; the chart's preflight
/// refuses a cluster with an older one.
pub const CRD_REVISION: u32 = 5;
/// The annotation of the definition that holds its revision.
pub const CRD_REVISION_ANNOTATION: &str = "krishiv.ai/crd-revision";
/// The field manager of `platformd`'s server-side applies (TA2.4 rule 1).
pub const FIELD_MANAGER: &str = "platformd";
/// The label naming the install an object belongs to (TA4.11 id as the value).
pub const INSTALL_LABEL: &str = "krishiv.ai/install";

/// Where the server finds the keys of `trustSecret`. It reloads the certificate, its key and the client CA.
pub const TRUST_DIR: &str = "/run/krishiv/trust";
/// Where the server finds the keys of `memberTokenSecret`. It reads the token at each call; Kubernetes can take a
/// minute or more to bring a changed Secret there.
pub const MEMBER_TOKEN_DIR: &str = "/run/krishiv/member-token";
/// Where the server finds the keys of `settingsConfigMap`.
pub const SETTINGS_DIR: &str = "/etc/krishiv/settings";

/// The condition that says whether the server answers.
const READY: &str = "Ready";
/// The reason of `Ready` once a suspended cluster has no Pod.
const SUSPENDED: &str = "Suspended";
/// The condition that says something is wrong, and its reason when the API server refuses one of the operator's writes.
const DEGRADED: &str = "Degraded";
const WRITE_REFUSED: &str = "WriteRefused";
/// The reasons of `Ready` for a spec the operator refuses: a setting, the image, the version, or the name of a Secret
/// or ConfigMap. Each is final for this generation while the operator keeps its options.
const REFUSED: [&str; 4] = [
    "InvalidSpec",
    "ImageNotAllowed",
    "VersionNotSupported",
    "NameNotAllowed",
];

/// What `platformd` asks for one member.
#[derive(CustomResource, Serialize, Deserialize, Clone, Debug, PartialEq, JsonSchema)]
#[kube(
    group = "cluster.krishiv.ai",
    version = "v1alpha1",
    kind = "KrishivCluster",
    plural = "krishivclusters",
    namespaced,
    status = "KrishivClusterStatus"
)]
#[serde(rename_all = "camelCase")]
pub struct KrishivClusterSpec {
    /// The engine version `image` holds.
    pub version: String,
    /// The image, pinned by digest.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image: Option<String>,
    /// Requests, equal to limits.
    pub resources: Resources,
    /// The Secret with the administrator's token. It or `trust_secret` is required.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_secret: Option<SecretKey>,
    /// The Secret with `cert.pem` and `key.pem`, which replace the image's own certificate; every key of it is a file
    /// in [`TRUST_DIR`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trust_secret: Option<String>,
    /// The Secret with the member's token for the platform; every key of it is a file in [`MEMBER_TOKEN_DIR`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub member_token_secret: Option<String>,
    /// The ConfigMap with `engine.conf`, read when the server starts (`settings` wins); every key of it is a file in
    /// [`SETTINGS_DIR`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settings_config_map: Option<String>,
    /// The member is to end; never cleared again.
    #[serde(default)]
    pub suspend: bool,
    /// Why `suspend` was set, one word.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suspend_reason: Option<String>,
    /// How long running queries may finish at a stop.
    pub drain_grace_seconds: i64,
    /// Engine settings. No secret.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub settings: BTreeMap<String, String>,
    /// Where the member's Pod runs, and under which runtime.
    #[serde(default, skip_serializing_if = "PodSettings::is_empty")]
    pub pod: PodSettings,
}

/// Settings of the member's Pod. A field that is not set is left out: any change of it makes a new Pod.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PodSettings {
    /// The labels a node must have.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub node_selector: BTreeMap<String, String>,
    /// The taints of a node that do not keep the Pod off it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tolerations: Vec<Toleration>,
    /// The `RuntimeClass`; the cluster's default runtime when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime_class_name: Option<String>,
}

impl PodSettings {
    /// Whether nothing is set.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// A member's size, as Kubernetes quantities.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Resources {
    /// CPU.
    pub cpu: String,
    /// Memory.
    pub memory: String,
    /// Disk of the node: spill, temporary files, logs and `/data`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ephemeral_storage: Option<String>,
}

impl Resources {
    /// The exact quantities of a size.
    #[must_use]
    pub fn new(cpu_millis: u32, memory_bytes: u64, ephemeral_storage_bytes: u64) -> Self {
        Self {
            cpu: format!("{cpu_millis}m"),
            memory: memory_bytes.to_string(),
            ephemeral_storage: Some(ephemeral_storage_bytes.to_string()),
        }
    }
}

/// One key of a Secret in the compute namespace.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SecretKey {
    /// The Secret's name.
    pub name: String,
    /// The key.
    pub key: String,
}

/// What the engine's operator last saw.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KrishivClusterStatus {
    /// The `metadata.generation` this status describes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_generation: Option<i64>,
    /// The servers whose Pods exist.
    #[serde(default)]
    pub coordinators: Vec<Coordinator>,
    /// The last end of a server that the operator saw.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_end: Option<ServerEnd>,
    /// `Ready`, `Upgrading` and `Degraded`.
    #[serde(default)]
    pub conditions: Vec<Condition>,
}

/// One server.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Coordinator {
    /// Which run of the server this is; absent while none runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub process: Option<String>,
    /// Whether it answers.
    #[serde(default)]
    pub ready: bool,
    /// When this run first answered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ready_at: Option<Time>,
}

/// How one run of a server ended.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ServerEnd {
    /// The run that ended.
    pub process: String,
    /// When it first answered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ready_at: Option<Time>,
    /// When it ended.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<Time>,
    /// The exit code; 0 after a drain that finished, absent when the run was lost with its node.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    /// The reason Kubernetes gives, such as `OOMKilled`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Where a member is in its one life.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Life {
    /// The operator has not looked at the object yet.
    Created,
    /// No answer yet, perhaps still in a queue for capacity, or none any more while it stops.
    Starting,
    /// The server answers.
    Ready {
        /// Since when.
        since: Option<Time>,
    },
    /// The member's run ended, or never comes.
    Ended {
        /// The exit code, when a server ran and its end was seen.
        code: Option<i32>,
        /// When it first answered.
        ready_at: Option<Time>,
        /// When it ended; absent when the operator did not see the end.
        finished_at: Option<Time>,
    },
}

/// The `Ready` condition of a status written for the object's current spec.
fn current_ready(object: &KrishivCluster) -> Option<&Condition> {
    let status = object.status.as_ref()?;
    if status.observed_generation != object.metadata.generation {
        return None;
    }
    status.conditions.iter().find(|c| c.type_ == READY)
}

fn is_refusal(ready: &Condition) -> bool {
    REFUSED.contains(&ready.reason.as_str())
}

/// Whether the status reports a write that the API server refused.
fn write_refused(object: &KrishivCluster) -> bool {
    object.status.as_ref().is_some_and(|s| {
        s.conditions
            .iter()
            .any(|c| c.type_ == DEGRADED && c.status == "True" && c.reason == WRITE_REFUSED)
    })
}

/// Whether the operator says no server runs and none will start: suspended with its Pod gone, or a refused spec that
/// has no Pod. An older status never says so, nor does one that reports a refused write: the refused write can be the
/// scale-down of the `StatefulSet`, which could still start a server. The operator tries it again.
#[must_use]
pub fn stopped(object: &KrishivCluster) -> bool {
    let no_pod = object
        .status
        .as_ref()
        .is_some_and(|s| s.coordinators.is_empty());
    no_pod
        && !write_refused(object)
        && current_ready(object).is_some_and(|c| {
            c.status == "False" && (is_refusal(c) || (object.spec.suspend && c.reason == SUSPENDED))
        })
}

/// The member's life as the object shows it (see the module doc).
#[must_use]
pub fn life(object: &KrishivCluster) -> Life {
    let Some(status) = &object.status else {
        return Life::Created;
    };
    // An end stays true for every later spec, so an older status may say it.
    if let Some(end) = &status.last_end {
        return Life::Ended {
            code: end.exit_code,
            ready_at: end.ready_at.clone(),
            finished_at: end.finished_at.clone(),
        };
    }
    let ready = current_ready(object);
    if stopped(object) {
        // A refusal ends no process: its time is the condition's. A suspended member's end was not seen, and the
        // condition only has the time the stop began.
        let refused = ready.filter(|c| is_refusal(c));
        return Life::Ended {
            code: None,
            ready_at: None,
            finished_at: refused.map(|c| c.last_transition_time.clone()),
        };
    }
    match status.coordinators.first() {
        Some(server) if server.ready && ready.is_some_and(|c| c.status == "True") => Life::Ready {
            since: server.ready_at.clone(),
        },
        _ => Life::Starting,
    }
}

/// The engine version of an image reference `<repository>:<version>@sha256:<digest>`; `None` without both parts.
#[must_use]
pub fn image_version(image: &str) -> Option<&str> {
    let (tagged, _) = image.split_once("@sha256:")?;
    // A colon before the last `/` is a registry's port.
    let name = tagged.rsplit('/').next()?;
    let (_, version) = name.split_once(':')?;
    (!version.is_empty()).then_some(version)
}

#[cfg(test)]
mod tests {
    #![expect(clippy::expect_used, reason = "tests")]

    use super::*;
    use serde_json::{Value, json};

    const T1: &str = "2026-12-25T01:00:00Z";
    const T2: &str = "2026-12-25T02:00:00Z";

    /// An object at generation 2 with `status`, read as the API server's JSON.
    fn object(suspend: bool, status: &Value) -> KrishivCluster {
        let mut o = json!({
            "apiVersion": "cluster.krishiv.ai/v1alpha1",
            "kind": "KrishivCluster",
            "metadata": {"name": "m-x", "generation": 2},
            "spec": {
                "version": "0.4.0",
                "resources": {"cpu": "4000m", "memory": "1024"},
                "authSecret": {"name": "m-x-auth", "key": "token"},
                "suspend": suspend,
                "drainGraceSeconds": 300,
            },
        });
        if !status.is_null() {
            o["status"] = status.clone();
        }
        serde_json::from_value(o).expect("the object reads")
    }

    fn ready(on: &str, reason: &str) -> Value {
        json!([{"type": "Ready", "status": on, "reason": reason, "message": "", "lastTransitionTime": T1}])
    }

    fn time(t: &str) -> Option<Time> {
        serde_json::from_value(json!(t)).ok()
    }

    fn up(ready: bool) -> Value {
        // `name`, `connectAddress` and `clusterId` are fields the types here leave out.
        json!([{"name": "m-x-0", "process": "u/0", "ready": ready, "readyAt": T1, "connectAddress": "h:15002"}])
    }

    #[test]
    fn a_member_is_created_then_starting_then_ready() {
        assert_eq!(life(&object(false, &Value::Null)), Life::Created);
        let starting = json!({"observedGeneration": 2, "coordinators": up(false), "conditions": ready("False", "Starting")});
        assert_eq!(life(&object(false, &starting)), Life::Starting);
        let queued = json!({"observedGeneration": 2, "coordinators": up(false), "conditions": ready("False", "Queued")});
        assert_eq!(life(&object(false, &queued)), Life::Starting);
        let running = json!({"observedGeneration": 2, "clusterId": "u", "coordinators": up(true), "conditions": ready("True", "PodReady")});
        assert_eq!(
            life(&object(false, &running)),
            Life::Ready { since: time(T1) }
        );
        // Written for an earlier spec.
        let old = json!({"observedGeneration": 1, "coordinators": up(true), "conditions": ready("True", "PodReady")});
        assert_eq!(life(&object(false, &old)), Life::Starting);
    }

    #[test]
    fn a_server_started_again_is_an_ended_member_that_is_not_stopped() {
        let again = json!({
            "observedGeneration": 2,
            "coordinators": up(true),
            "conditions": ready("True", "PodReady"),
            "lastEnd": {"process": "u/0", "readyAt": T1, "finishedAt": T2, "exitCode": 137, "reason": "OOMKilled"},
        });
        let object = object(false, &again);
        assert_eq!(
            life(&object),
            Life::Ended {
                code: Some(137),
                ready_at: time(T1),
                finished_at: time(T2)
            }
        );
        assert!(!stopped(&object), "its server runs again");
    }

    #[test]
    fn a_run_lost_with_its_node_ends_the_member_without_a_code() {
        let lost = json!({
            "observedGeneration": 2,
            "coordinators": up(true),
            "conditions": ready("True", "PodReady"),
            "lastEnd": {"process": "t/0"},
        });
        assert_eq!(
            life(&object(false, &lost)),
            Life::Ended {
                code: None,
                ready_at: None,
                finished_at: None
            }
        );
    }

    #[test]
    fn the_named_objects_are_written_under_the_engines_names() {
        let mut spec = object(false, &Value::Null).spec;
        spec.auth_secret = None;
        spec.trust_secret = Some("m-x-trust".to_owned());
        spec.member_token_secret = Some("m-x-member".to_owned());
        spec.settings_config_map = Some("m-x-settings".to_owned());
        let v = serde_json::to_value(spec).unwrap_or_default();
        assert_eq!(v["trustSecret"], "m-x-trust");
        assert_eq!(v["memberTokenSecret"], "m-x-member");
        assert_eq!(v["settingsConfigMap"], "m-x-settings");
        assert_eq!(v.get("authSecret"), None);
    }

    #[test]
    fn the_pod_settings_are_written_only_when_there_are_any() {
        let mut spec = object(false, &Value::Null).spec;
        assert_eq!(serde_json::to_value(&spec).expect("json").get("pod"), None);
        spec.pod = PodSettings {
            node_selector: BTreeMap::from([("example.com/pool".to_owned(), "a".to_owned())]),
            tolerations: vec![Toleration {
                key: Some("example.com/pool".to_owned()),
                ..Toleration::default()
            }],
            runtime_class_name: Some("sandboxed".to_owned()),
        };
        assert_eq!(
            serde_json::to_value(&spec).expect("json")["pod"],
            json!({
                "nodeSelector": {"example.com/pool": "a"},
                "tolerations": [{"key": "example.com/pool"}],
                "runtimeClassName": "sandboxed",
            })
        );
    }

    #[test]
    fn a_suspended_member_ends_when_its_pod_is_gone() {
        let stopping = json!({"observedGeneration": 2, "coordinators": up(false), "conditions": ready("False", "Stopping")});
        assert_eq!(life(&object(true, &stopping)), Life::Starting);
        assert!(!stopped(&object(true, &stopping)));
        let gone = json!({"observedGeneration": 2, "coordinators": [], "conditions": ready("False", "Suspended")});
        assert!(stopped(&object(true, &gone)));
        assert_eq!(
            life(&object(true, &gone)),
            Life::Ended {
                code: None,
                ready_at: None,
                finished_at: None
            }
        );
        let older = json!({"observedGeneration": 1, "coordinators": [], "conditions": ready("False", "Suspended")});
        assert!(!stopped(&object(true, &older)));
    }

    #[test]
    fn a_member_whose_scale_down_is_refused_has_not_stopped() {
        for (suspend, reason) in [(true, "Suspended"), (false, "InvalidSpec")] {
            let with = |on: &str, why: &str| {
                let status = json!({"observedGeneration": 2, "coordinators": [], "conditions": [
                    {"type": "Ready", "status": "False", "reason": reason, "message": "", "lastTransitionTime": T1},
                    {"type": "Degraded", "status": on, "reason": why, "message": "", "lastTransitionTime": T1},
                ]});
                object(suspend, &status)
            };
            let refused = with("True", "WriteRefused");
            assert!(!stopped(&refused), "{reason}");
            assert_eq!(life(&refused), Life::Starting, "{reason}");
            assert!(stopped(&with("False", "AsExpected")), "{reason}");
        }
    }

    #[test]
    fn a_refused_spec_ends_the_member_only_without_a_pod() {
        for reason in REFUSED {
            let refused = json!({"observedGeneration": 2, "coordinators": [], "conditions": ready("False", reason)});
            assert!(stopped(&object(false, &refused)), "{reason}");
            assert_eq!(
                life(&object(false, &refused)),
                Life::Ended {
                    code: None,
                    ready_at: None,
                    finished_at: time(T1)
                },
                "{reason}"
            );
        }
        let held = json!({"observedGeneration": 2, "coordinators": up(false), "conditions": ready("False", "InvalidSpec")});
        assert!(!stopped(&object(false, &held)));
        // Another cluster's object under one of its names: someone can delete that, so it is not the end.
        let conflict = json!({"observedGeneration": 2, "coordinators": [], "conditions": ready("False", "Conflict")});
        assert_eq!(life(&object(false, &conflict)), Life::Starting);
    }

    #[test]
    fn a_size_is_written_as_exact_quantities() {
        let r = serde_json::to_value(Resources::new(4000, 16 << 30, 100 << 30)).unwrap_or_default();
        assert_eq!(
            r,
            json!({"cpu": "4000m", "memory": "17179869184", "ephemeralStorage": "107374182400"})
        );
    }

    #[test]
    fn the_version_is_the_tag_of_a_pinned_image() {
        assert_eq!(
            image_version("ghcr.io/k/krishiv:0.4.0@sha256:00"),
            Some("0.4.0")
        );
        assert_eq!(
            image_version("localhost:5000/krishiv:0.4.0@sha256:00"),
            Some("0.4.0")
        );
        for no in [
            "localhost:5000/krishiv@sha256:00",
            "krishiv:0.4.0",
            "krishiv:@sha256:00",
        ] {
            assert_eq!(image_version(no), None, "{no}");
        }
    }
}
