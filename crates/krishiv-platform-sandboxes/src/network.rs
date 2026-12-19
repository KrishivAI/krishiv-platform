// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What a sandbox may reach: the workspace's network setting, resolved for one request.

use std::collections::BTreeSet;

use krishiv_platform_api::sandboxes::RequestedBy;
use krishiv_platform_sandbox_backend::{AllowedHost, Egress, InCellEndpoint, IpRange};
use serde_json::{Map, Value, json};

/// The port of HTTPS, which a host without a port covers.
const HTTPS: u16 = 443;

/// The network setting of a workspace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkspaceNetwork {
    /// Every public address. The private ranges of the install stay closed.
    Open,
    /// Only these hosts.
    Allowlist(BTreeSet<AllowedHost>),
    /// A workspace on trial reaches nothing outside the cell.
    Trial,
}

/// The workspace's network setting does not let its Git operations reach this host.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("the workspace's network setting does not allow {host}:{port}")]
pub struct HostNotAllowed {
    /// The host.
    pub host: String,
    /// The port.
    pub port: u16,
}

/// The egress policy of a sandbox for `requested_by`. `private` are the ranges an open network still refuses.
///
/// Nobody gets [`Egress::DenyAll`]: it would close the in-cell endpoints too.
///
/// # Errors
/// [`HostNotAllowed`] for a Git operation to a host the workspace may not reach.
pub fn egress(
    network: &WorkspaceNetwork,
    private: &[IpRange],
    requested_by: &RequestedBy,
) -> Result<Egress, HostNotAllowed> {
    if let RequestedBy::GitOperation { host, port, .. } = requested_by {
        if !allows(network, host, *port) {
            return Err(HostNotAllowed {
                host: host.clone(),
                port: *port,
            });
        }
        return Ok(Egress::Allowlist(BTreeSet::from([AllowedHost {
            name: host.to_ascii_lowercase(),
            port: Some(*port),
        }])));
    }
    Ok(match network {
        WorkspaceNetwork::Open => Egress::OpenMinus(private.to_vec()),
        WorkspaceNetwork::Allowlist(hosts) => Egress::Allowlist(hosts.clone()),
        WorkspaceNetwork::Trial => Egress::Allowlist(BTreeSet::new()),
    })
}

/// Whether the setting lets a Git operation reach `host` on `port`, over TLS.
fn allows(network: &WorkspaceNetwork, host: &str, port: u16) -> bool {
    match network {
        WorkspaceNetwork::Open => true,
        WorkspaceNetwork::Trial => false,
        WorkspaceNetwork::Allowlist(hosts) => hosts.iter().any(|allowed| {
            allowed.name.eq_ignore_ascii_case(host) && allowed.port.unwrap_or(HTTPS) == port
        }),
    }
}

/// The resolved policy as `sandboxes.network_policy` keeps it: what this sandbox was allowed, whatever the setting
/// says later.
#[must_use]
pub fn record(egress: &Egress, in_cell: &[InCellEndpoint]) -> Map<String, Value> {
    let outside = match egress {
        Egress::DenyAll => json!({"kind": "deny_all"}),
        Egress::Allowlist(hosts) => json!({
            "kind": "allowlist",
            "hosts": hosts
                .iter()
                .map(|h| json!({"name": h.name, "port": h.port}))
                .collect::<Vec<_>>(),
        }),
        Egress::OpenMinus(ranges) => json!({
            "kind": "open_minus",
            "ranges": ranges
                .iter()
                .map(|r| format!("{}/{}", r.network, r.prefix))
                .collect::<Vec<_>>(),
        }),
    };
    let inside = in_cell
        .iter()
        .map(|e| json!({"name": e.name, "host": e.host, "port": e.port}))
        .collect::<Vec<_>>();
    Map::from_iter([
        ("egress".to_owned(), outside),
        ("in_cell".to_owned(), Value::Array(inside)),
    ])
}

#[cfg(test)]
mod tests {
    use std::net::{IpAddr, Ipv4Addr};

    use uuid::Uuid;

    use super::*;

    const PRIVATE: IpRange = IpRange {
        network: IpAddr::V4(Ipv4Addr::new(10, 0, 0, 0)),
        prefix: 8,
    };

    fn git(host: &str, port: u16) -> RequestedBy {
        RequestedBy::GitOperation {
            copy: Uuid::nil(),
            operation: Uuid::nil(),
            host: host.to_owned(),
            port,
        }
    }

    fn hosts(list: &[(&str, Option<u16>)]) -> WorkspaceNetwork {
        WorkspaceNetwork::Allowlist(
            list.iter()
                .map(|(name, port)| AllowedHost {
                    name: (*name).to_owned(),
                    port: *port,
                })
                .collect(),
        )
    }

    #[test]
    fn user_code_gets_the_workspace_setting_and_the_cell_stays_reachable() {
        let notebook = RequestedBy::Notebook(Uuid::nil());
        let of = |network: &WorkspaceNetwork| egress(network, &[PRIVATE], &notebook);
        assert_eq!(
            of(&WorkspaceNetwork::Open),
            Ok(Egress::OpenMinus(vec![PRIVATE]))
        );
        assert_eq!(
            of(&hosts(&[("pypi.org", None)])),
            Ok(Egress::Allowlist(BTreeSet::from([AllowedHost::web(
                "pypi.org"
            )])))
        );
        assert_eq!(
            of(&WorkspaceNetwork::Trial),
            Ok(Egress::Allowlist(BTreeSet::new()))
        );
    }

    #[test]
    fn a_git_operation_reaches_its_own_host_and_no_other() {
        let only = Ok(Egress::Allowlist(BTreeSet::from([AllowedHost {
            name: "git.example.com".to_owned(),
            port: Some(443),
        }])));
        for network in [
            WorkspaceNetwork::Open,
            hosts(&[("pypi.org", None), ("git.example.com", None)]),
            hosts(&[("Git.Example.com", Some(443))]),
        ] {
            assert_eq!(
                egress(&network, &[PRIVATE], &git("GIT.example.com", 443)),
                only,
                "{network:?}"
            );
        }
    }

    #[test]
    fn a_git_host_outside_the_setting_is_refused() {
        for (network, port) in [
            (WorkspaceNetwork::Trial, 443),
            (hosts(&[]), 443),
            (hosts(&[("example.com", None)]), 443),
            (hosts(&[("git.example.com", None)]), 8443),
            // The web's ports without TLS do not count: a Git operation speaks TLS.
            (hosts(&[("git.example.com", None)]), 80),
            (hosts(&[("git.example.com", Some(8443))]), 443),
        ] {
            assert!(
                egress(&network, &[PRIVATE], &git("git.example.com", port)).is_err(),
                "{network:?} {port}"
            );
        }
    }

    #[test]
    fn the_record_says_what_was_allowed() {
        let endpoint = InCellEndpoint {
            name: "router".to_owned(),
            host: "10.0.0.7".to_owned(),
            port: 8443,
        };
        assert_eq!(
            Value::Object(record(&Egress::OpenMinus(vec![PRIVATE]), &[endpoint])),
            json!({
                "egress": {"kind": "open_minus", "ranges": ["10.0.0.0/8"]},
                "in_cell": [{"name": "router", "host": "10.0.0.7", "port": 8443}],
            })
        );
        assert_eq!(
            Value::Object(record(
                &Egress::Allowlist(BTreeSet::from([AllowedHost::web("pypi.org")])),
                &[]
            )),
            json!({
                "egress": {"kind": "allowlist", "hosts": [{"name": "pypi.org", "port": null}]},
                "in_cell": [],
            })
        );
    }
}
