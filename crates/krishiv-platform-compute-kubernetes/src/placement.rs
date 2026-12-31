// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Where an organization's members run: the namespace, and the nodes.
//!
//! [`Placement::PerOrganization`] keeps organizations apart: each has a namespace of its own, and its members run only
//! on nodes that carry its label, which are tainted so that nothing else runs there. Whoever runs the cluster makes the
//! namespace (with its operator, rights and network rules) and the nodes; `platformd` makes neither. It checks that the
//! namespace names the install and the organization before it writes a member there, and a member without a node of
//! its organization waits.

use std::collections::BTreeMap;

use uuid::Uuid;

use crate::backend::ORG_LABEL;
use crate::engine_cluster::{PodSettings, Toleration};
use crate::names;

/// The label of an organization's nodes; its value is the organization's id. A kubelet cannot set a label under
/// `node-restriction.kubernetes.io` on its own node, so a node cannot move itself to another organization.
pub const NODE_ORG_LABEL: &str = "krishiv.node-restriction.kubernetes.io/org";
/// The key of the `NoSchedule` taint of an organization's nodes; its value is the organization's id.
pub const NODE_ORG_TAINT: &str = "krishiv.ai/org";
/// The characters an organization takes in a namespace name.
const ORG_CHARS: usize = 26;
/// The longest prefix of a namespace name: a name has at most 63 characters.
pub const MAX_PREFIX: usize = 63 - ORG_CHARS;

/// Where members run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Placement {
    /// Every organization in one namespace, on any node.
    Shared {
        /// The namespace.
        namespace: String,
    },
    /// Every organization in a namespace and on nodes of its own.
    PerOrganization {
        /// What the namespaces' names start with.
        prefix: NamespacePrefix,
    },
}

/// The start of the organizations' namespace names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NamespacePrefix(String);

/// A text that no namespace name can start with.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error(
    "not a namespace prefix: at most {MAX_PREFIX} lower-case letters, digits and `-`, the first a letter, the last `-`"
)]
pub struct BadPrefix;

impl NamespacePrefix {
    /// `text` as a prefix.
    ///
    /// # Errors
    /// [`BadPrefix`] when a name that starts with it is not a DNS label, or could run into the organization's part.
    pub fn parse(text: &str) -> Result<Self, BadPrefix> {
        let fits = text.len() <= MAX_PREFIX
            && text.ends_with('-')
            && text.starts_with(|c: char| c.is_ascii_lowercase())
            && text
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
        fits.then(|| Self(text.to_owned())).ok_or(BadPrefix)
    }

    /// Its text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl Placement {
    /// The namespace of `org`'s members. Under [`Placement::PerOrganization`] the whole id is in it, so two
    /// organizations never share one.
    #[must_use]
    pub fn namespace(&self, org: Uuid) -> String {
        match self {
            Self::Shared { namespace } => namespace.clone(),
            Self::PerOrganization { prefix } => {
                format!("{}{}", prefix.0, names::base32(org.as_bytes()))
            }
        }
    }

    /// Whether `namespace`, with these labels, is the one of the organization its label names. One left from another
    /// prefix is not.
    #[must_use]
    pub fn is_home(&self, namespace: &str, labels: &BTreeMap<String, String>) -> bool {
        labels
            .get(ORG_LABEL)
            .and_then(|org| Uuid::parse_str(org).ok())
            .is_some_and(|org| self.namespace(org) == namespace)
    }

    /// Whether `namespace` is called as an organization's is, whatever its labels say. The name of another prefix never
    /// is: the organization's part has no `-`, and a prefix ends with one.
    #[must_use]
    pub fn names(&self, namespace: &str) -> bool {
        match self {
            Self::Shared { namespace: shared } => shared == namespace,
            Self::PerOrganization { prefix } => {
                namespace.strip_prefix(&prefix.0).is_some_and(|org| {
                    org.len() == ORG_CHARS
                        && org
                            .bytes()
                            .all(|b| b.is_ascii_lowercase() || (b'2'..=b'7').contains(&b))
                })
            }
        }
    }

    /// Whether a Pod with the settings `pod` can only run on `org`'s nodes, where it has nodes of its own.
    #[must_use]
    pub fn keeps(&self, org: Uuid, pod: &PodSettings) -> bool {
        self.pod(org)
            .node_selector
            .iter()
            .all(|(label, value)| pod.node_selector.get(label) == Some(value))
    }

    /// The pod settings that keep `org`'s members on its nodes.
    #[must_use]
    pub fn pod(&self, org: Uuid) -> PodSettings {
        match self {
            Self::Shared { .. } => PodSettings::default(),
            Self::PerOrganization { .. } => PodSettings {
                node_selector: BTreeMap::from([(NODE_ORG_LABEL.to_owned(), org.to_string())]),
                tolerations: vec![Toleration {
                    key: Some(NODE_ORG_TAINT.to_owned()),
                    operator: Some("Equal".to_owned()),
                    value: Some(org.to_string()),
                    effect: Some("NoSchedule".to_owned()),
                    ..Toleration::default()
                }],
                runtime_class_name: None,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    #![expect(clippy::expect_used, reason = "tests")]

    use std::collections::BTreeSet;

    use super::*;

    fn per_organization(prefix: &str) -> Placement {
        Placement::PerOrganization {
            prefix: NamespacePrefix::parse(prefix).expect("a prefix"),
        }
    }

    /// Ids that differ in one bit each, and the ends of the range.
    fn organizations() -> Vec<Uuid> {
        let base = 0x0193_b8a2_7c41_7d2e_8f00_1234_5678_9abc_u128;
        (0..128)
            .map(|bit| Uuid::from_u128(base ^ (1 << bit)))
            .chain([Uuid::from_u128(base), Uuid::nil(), Uuid::max()])
            .collect()
    }

    #[test]
    fn two_organizations_never_share_a_namespace_or_a_node() {
        let placement = per_organization("krishiv-org-");
        let orgs = organizations();
        let namespaces: BTreeSet<_> = orgs.iter().map(|o| placement.namespace(*o)).collect();
        assert_eq!(namespaces.len(), orgs.len());
        for a in &orgs {
            let pod = placement.pod(*a);
            for b in &orgs {
                let selects = pod.node_selector.get(NODE_ORG_LABEL) == Some(&b.to_string());
                assert_eq!(selects, a == b, "{a} on a node of {b}");
                let tolerates = pod.tolerations.iter().any(|t| {
                    t.key.as_deref() != Some(NODE_ORG_TAINT)
                        || t.operator.as_deref() != Some("Equal")
                        || t.value.as_deref() == Some(b.to_string().as_str())
                });
                assert_eq!(tolerates, a == b, "{a} tolerates the taint of {b}");
            }
        }
    }

    #[test]
    fn an_organizations_namespace_is_known_by_its_name() {
        let placement = per_organization("o-");
        for org in organizations() {
            let name = placement.namespace(org);
            assert!(placement.names(&name), "{name}");
            for prefix in ["o-o-", "p-", "oo-"] {
                let other = per_organization(prefix).namespace(org);
                assert!(!placement.names(&other), "{other}");
            }
            assert!(!placement.names(&format!("{name}a")), "{name}");
            assert!(!placement.names(&name[..name.len() - 1]), "{name}");
        }
        assert!(!placement.names("o-abcdefghijklmnopqrstuvwxy1"));
    }

    #[test]
    fn a_namespace_name_is_a_dns_label_with_the_longest_prefix_too() {
        let longest = format!("{}-", "a".repeat(MAX_PREFIX - 1));
        for prefix in ["o-", longest.as_str()] {
            let name = per_organization(prefix).namespace(Uuid::max());
            assert!(name.len() <= 63, "{name}");
            assert!(name.starts_with(prefix) && !name.ends_with('-'), "{name}");
        }
    }

    #[test]
    fn a_prefix_that_makes_no_name_is_refused() {
        let long = format!("{}-", "a".repeat(MAX_PREFIX));
        for bad in [
            "",
            "-",
            "org",
            "1org-",
            "Org-",
            "org_-",
            "a.b-",
            long.as_str(),
        ] {
            assert_eq!(NamespacePrefix::parse(bad), Err(BadPrefix), "{bad}");
        }
    }

    #[test]
    fn the_shared_placement_asks_nothing_of_the_nodes() {
        let shared = Placement::Shared {
            namespace: "krishiv-computes".to_owned(),
        };
        assert_eq!(shared.namespace(Uuid::max()), "krishiv-computes");
        assert!(shared.pod(Uuid::max()).is_empty());
    }
}
