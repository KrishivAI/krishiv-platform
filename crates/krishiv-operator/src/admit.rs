// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The first step of a reconcile: whether the operator looks at an object at all, and whether it takes
//! its spec. Pure: the object and the configuration in, a [`Decision`] out; the reconcile loop writes `status`.
//!
//! - An object without this install's `krishiv.ai/install` label is not this operator's: [`Decision::NotMine`].
//!   The watch already selects by the label, so this guards a label changed by hand between the watch and the
//!   reconcile (its Pod keeps running).
//!   An object outside the operator's `namespace` is not its either.
//! - An image off the allow-list is refused: `SpecAccepted=False` with reason `ImageNotAllowed`, phase
//!   `Refused`, and no Pod, ever, for that object.
//! - A `krishiv.ai/member` label that is missing or differs from `spec.memberId` is refused
//!   (`MemberLabelMismatch`): the label selects the member's Pod for its Service, so a wrong
//!   one would point clients at another member's Pod, or at every Pod of the install.
//! - A `engineConfigRef` or `trust` reference that is not the object's name with its suffix is refused
//!   (`MemberRefMismatch`): the Pod mounts what they name, which must not be another member's.

use krishiv_platform_compute_kubernetes::crd::{self, KrishivCompute};

use crate::config::OperatorConfig;
use crate::pod::MEMBER_LABEL;

/// What the reconcile does with one object.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    /// Another install's object, or one with no install label: leave it and its Pod alone.
    NotMine,
    /// Refused: write `SpecAccepted=False` with this reason and message, phase `Refused`; make no Pod.
    Refuse {
        /// A word of [`crd::reason`].
        reason: &'static str,
        /// The condition's message.
        message: String,
    },
    /// Taken: go on to the Pod.
    Accept,
}

/// Decides for `object` under `config`.
#[must_use]
pub fn decide(object: &KrishivCompute, config: &OperatorConfig) -> Decision {
    let install = object
        .metadata
        .labels
        .as_ref()
        .and_then(|l| l.get(crd::INSTALL_LABEL));
    if install.map(String::as_str) != Some(config.install_id())
        || object.metadata.namespace.as_deref() != Some(config.namespace())
    {
        return Decision::NotMine;
    }
    if !config.image_allowed(&object.spec.image) {
        return Decision::Refuse {
            reason: crd::reason::IMAGE_NOT_ALLOWED,
            message: format!(
                "the image {:?} is not under this operator's allowed registry prefixes",
                object.spec.image
            ),
        };
    }
    let member = object
        .metadata
        .labels
        .as_ref()
        .and_then(|l| l.get(MEMBER_LABEL));
    if member != Some(&object.spec.member_id) {
        return Decision::Refuse {
            reason: crd::reason::MEMBER_LABEL_MISMATCH,
            message: format!(
                "the {MEMBER_LABEL} label is {:?}, not spec.memberId {:?}",
                member, object.spec.member_id
            ),
        };
    }
    // The Pod mounts what these name, so they must be this object's own.
    let spec = &object.spec;
    let name = object.metadata.name.as_deref().unwrap_or_default();
    for (field, value, suffix) in [
        ("engineConfigRef", &spec.engine_config_ref, "cfg"),
        ("trust.materialRef", &spec.trust.material_ref, "trust"),
        ("trust.memberTokenRef", &spec.trust.member_token_ref, "tok"),
        (
            "trust.collectorTokenRef",
            &spec.trust.collector_token_ref,
            "coltok",
        ),
    ] {
        if *value != format!("{name}-{suffix}") {
            return Decision::Refuse {
                reason: crd::reason::MEMBER_REF_MISMATCH,
                message: format!("{field} is {value:?}, not {name}-{suffix}"),
            };
        }
    }
    Decision::Accept
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config() -> Result<OperatorConfig, String> {
        OperatorConfig::parse(
            "[operator]\ninstall_id = \"inst-1\"\nnamespace = \"krishiv-computes\"\n\
             image_prefixes = [\"registry.example/\"]\n\
             operator_image = \"registry.example/operator:1\"\n\
             collector_image = \"registry.example/collector:1\"\n\
             engine_min_version = \"0.4.0\"\n",
        )
        .map_err(|e| e.to_string())
    }

    fn object(install: Option<&str>, image: &str) -> Result<KrishivCompute, String> {
        let labels = install.map_or(
            serde_json::json!({ MEMBER_LABEL: "mem_0000000000000000000000000" }),
            |i| serde_json::json!({ crd::INSTALL_LABEL: i, MEMBER_LABEL: "mem_0000000000000000000000000" }),
        );
        serde_json::from_value(serde_json::json!({
            "apiVersion": "compute.krishiv.ai/v1alpha1",
            "kind": "KrishivCompute",
            "metadata": {"name": "m-x", "namespace": "krishiv-computes", "labels": labels},
            "spec": {
                "memberId": "mem_0000000000000000000000000",
                "image": image,
                "sparkVersion": "4.2",
                "workers": 0,
                "size": {"cpuMillis": 4000, "memoryBytes": 1_u64 << 34, "ephemeralStorageBytes": 1_u64 << 36},
                "engineConfigRef": "m-x-cfg",
                "trust": {"materialRef": "m-x-trust", "memberTokenRef": "m-x-tok", "collectorTokenRef": "m-x-coltok"},
                "drainGraceSeconds": 300,
                "suspend": false
            }
        }))
        .map_err(|e| e.to_string())
    }

    #[test]
    fn an_object_of_this_install_with_an_allowed_image_is_taken() -> Result<(), String> {
        let d = decide(
            &object(Some("inst-1"), "registry.example/krishiv@sha256:00")?,
            &config()?,
        );
        assert_eq!(d, Decision::Accept);
        Ok(())
    }

    #[test]
    fn a_reference_to_another_objects_secret_is_refused() -> Result<(), String> {
        let mut obj = object(Some("inst-1"), "registry.example/krishiv@sha256:00")?;
        obj.spec.trust.member_token_ref = "m-other-tok".to_owned();
        let d = decide(&obj, &config()?);
        assert!(
            matches!(&d, Decision::Refuse { reason, .. } if *reason == crd::reason::MEMBER_REF_MISMATCH),
            "{d:?}"
        );
        Ok(())
    }

    #[test]
    fn another_installs_object_or_an_unlabelled_one_is_left_alone() -> Result<(), String> {
        let c = config()?;
        for install in [Some("inst-2"), Some(""), None] {
            let d = decide(&object(install, "registry.example/krishiv:1")?, &c);
            assert_eq!(d, Decision::NotMine, "install label {install:?}");
        }
        let mut elsewhere = object(Some("inst-1"), "registry.example/krishiv:1")?;
        elsewhere.metadata.namespace = Some("default".to_owned());
        assert_eq!(decide(&elsewhere, &c), Decision::NotMine);
        Ok(())
    }

    #[test]
    fn an_object_whose_member_label_is_missing_or_another_gets_no_pod() -> Result<(), String> {
        let c = config()?;
        for label in [None, Some("mem_1111111111111111111111111"), Some("")] {
            let mut obj = object(Some("inst-1"), "registry.example/krishiv:1")?;
            let labels = obj.metadata.labels.get_or_insert_default();
            match label {
                Some(l) => labels.insert(MEMBER_LABEL.to_owned(), l.to_owned()),
                None => labels.remove(MEMBER_LABEL),
            };
            match decide(&obj, &c) {
                Decision::Refuse { reason, .. } => {
                    assert_eq!(reason, crd::reason::MEMBER_LABEL_MISMATCH, "{label:?}");
                }
                other => return Err(format!("{label:?}: {other:?}")),
            }
        }
        Ok(())
    }

    #[test]
    fn an_object_naming_an_image_off_the_list_gets_no_pod() -> Result<(), String> {
        let c = config()?;
        for image in [
            "docker.io/library/busybox",
            "registry.example.evil/krishiv:1",
            "registry.example/",
        ] {
            match decide(&object(Some("inst-1"), image)?, &c) {
                Decision::Refuse { reason, message } => {
                    assert_eq!(reason, crd::reason::IMAGE_NOT_ALLOWED);
                    assert!(message.contains(image), "{message}");
                }
                other => return Err(format!("{image}: {other:?}")),
            }
        }
        Ok(())
    }
}
