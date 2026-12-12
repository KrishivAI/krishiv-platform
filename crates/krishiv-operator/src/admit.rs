// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! The first step of a reconcile (#190, F11): whether the operator looks at an object at all, and whether it takes
//! its spec. Pure: the object and the configuration in, a [`Decision`] out; the reconcile loop writes `status`.
//!
//! - An object without this install's `krishiv.ai/install` label is not this operator's: [`Decision::NotMine`].
//!   The watch already selects by the label, so this guards a label changed by hand between the watch and the
//!   reconcile (#190 nit 3: the object leaves every operator's view, its Pod keeps running).
//! - An image off the allow-list is refused: `SpecAccepted=False` with reason `ImageNotAllowed`, phase
//!   `Refused`, and no Pod, ever, for that object.

use krishiv_platform_compute_kubernetes::crd::{self, KrishivCompute};

use crate::config::OperatorConfig;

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
    if install.map(String::as_str) != Some(config.install_id()) {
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
    Decision::Accept
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config() -> Result<OperatorConfig, String> {
        OperatorConfig::parse(
            "[operator]\ninstall_id = \"inst-1\"\nimage_prefixes = [\"registry.example/\"]\n\
             fetch_image = \"registry.example/fetch:1\"\n\
             collector_image = \"registry.example/collector:1\"\n",
        )
        .map_err(|e| e.to_string())
    }

    fn object(install: Option<&str>, image: &str) -> Result<KrishivCompute, String> {
        let labels = install.map_or(
            serde_json::json!({}),
            |i| serde_json::json!({ crd::INSTALL_LABEL: i }),
        );
        serde_json::from_value(serde_json::json!({
            "apiVersion": "compute.krishiv.ai/v1alpha1",
            "kind": "KrishivCompute",
            "metadata": {"name": "m-x", "labels": labels},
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
    fn another_installs_object_or_an_unlabelled_one_is_left_alone() -> Result<(), String> {
        let c = config()?;
        for install in [Some("inst-2"), Some(""), None] {
            let d = decide(&object(install, "registry.example/krishiv:1")?, &c);
            assert_eq!(d, Decision::NotMine, "install label {install:?}");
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
