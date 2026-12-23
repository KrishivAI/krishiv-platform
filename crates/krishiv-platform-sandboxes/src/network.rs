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

/// The workspace's network setting does not allow a host the request has to reach.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("the workspace's network setting does not allow {host}:{port}")]
pub struct HostNotAllowed {
    /// The host.
    pub host: String,
    /// The port.
    pub port: u16,
}

/// The egress policy of a sandbox for `requested_by`. `private` are the ranges an open network still refuses, and
/// `packages` the package hosts an admin has listed.
///
/// Nobody gets [`Egress::DenyAll`]: it would close the in-cell endpoints too.
///
/// # Errors
/// [`HostNotAllowed`] for a Git operation or an ingest with a host the workspace may not reach.
pub fn egress(
    network: &WorkspaceNetwork,
    private: &[IpRange],
    packages: &BTreeSet<AllowedHost>,
    requested_by: &RequestedBy,
) -> Result<Egress, HostNotAllowed> {
    match requested_by {
        RequestedBy::GitOperation { host, port, .. } => only(network, [(host, *port)]),
        RequestedBy::Ingest { hosts, .. } => {
            only(network, hosts.iter().map(|host| (&host.name, host.port)))
        }
        RequestedBy::Route { packages: true, .. } => Ok(Egress::Allowlist(
            packages
                .iter()
                .filter_map(|host| within(network, host))
                .collect(),
        )),
        RequestedBy::Route {
            packages: false, ..
        } => Ok(Egress::Allowlist(BTreeSet::new())),
        RequestedBy::Notebook(_) | RequestedBy::Run { .. } => Ok(match network {
            WorkspaceNetwork::Open => Egress::OpenMinus(private.to_vec()),
            WorkspaceNetwork::Allowlist(hosts) => Egress::Allowlist(hosts.clone()),
            WorkspaceNetwork::Trial => Egress::Allowlist(BTreeSet::new()),
        }),
    }
}

/// Exactly `hosts`, when the setting allows every one.
fn only<'a>(
    network: &WorkspaceNetwork,
    hosts: impl IntoIterator<Item = (&'a String, u16)>,
) -> Result<Egress, HostNotAllowed> {
    hosts
        .into_iter()
        .map(|(host, port)| {
            if allows(network, host, port) {
                Ok(AllowedHost {
                    name: host.to_ascii_lowercase(),
                    port: Some(port),
                })
            } else {
                Err(HostNotAllowed {
                    host: host.clone(),
                    port,
                })
            }
        })
        .collect::<Result<_, _>>()
        .map(Egress::Allowlist)
}

/// What the setting leaves of a listed `host`: never more than either of them allows.
fn within(network: &WorkspaceNetwork, host: &AllowedHost) -> Option<AllowedHost> {
    let name = host.name.to_ascii_lowercase();
    let web = match network {
        WorkspaceNetwork::Trial => return None,
        WorkspaceNetwork::Open => true,
        WorkspaceNetwork::Allowlist(hosts) => hosts
            .iter()
            .any(|allowed| allowed.port.is_none() && allowed.name.eq_ignore_ascii_case(&name)),
    };
    let port = match host.port {
        None if web => None,
        // The setting may allow its HTTPS alone.
        port => Some(port.unwrap_or(HTTPS)),
    };
    (web && port.is_none() || port.is_some_and(|port| allows(network, &name, port)))
        .then_some(AllowedHost { name, port })
}

/// Whether the setting lets a sandbox reach `host` on `port`, over TLS.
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

    use krishiv_platform_api::sandboxes::{ComputeRoute, SourceHost, TaskAttempt};
    use krishiv_platform_types::{JobId, PlatformId, RunId};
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
        WorkspaceNetwork::Allowlist(allowed(list))
    }

    fn allowed(list: &[(&str, Option<u16>)]) -> BTreeSet<AllowedHost> {
        list.iter()
            .map(|(name, port)| AllowedHost {
                name: (*name).to_owned(),
                port: *port,
            })
            .collect()
    }

    #[test]
    fn user_code_gets_the_workspace_setting_and_the_cell_stays_reachable() {
        let notebook = RequestedBy::Notebook(Uuid::nil());
        let of =
            |network: &WorkspaceNetwork| egress(network, &[PRIVATE], &BTreeSet::new(), &notebook);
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
                egress(
                    &network,
                    &[PRIVATE],
                    &BTreeSet::new(),
                    &git("GIT.example.com", 443)
                ),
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
                egress(
                    &network,
                    &[PRIVATE],
                    &BTreeSet::new(),
                    &git("git.example.com", port)
                )
                .is_err(),
                "{network:?} {port}"
            );
        }
    }

    fn attempt() -> TaskAttempt {
        TaskAttempt {
            job: JobId::from_uuid(Uuid::nil()),
            run: RunId::from_uuid(Uuid::nil()),
            task: "load".to_owned(),
            repair_pass: 0,
            attempt: 1,
        }
    }

    fn of_ingest(network: &WorkspaceNetwork, to: &[(&str, u16)]) -> Result<Egress, HostNotAllowed> {
        let ingest = RequestedBy::Ingest {
            attempt: attempt(),
            hosts: to
                .iter()
                .map(|(name, port)| SourceHost {
                    name: (*name).to_owned(),
                    port: *port,
                })
                .collect(),
        };
        let packages = BTreeSet::from([AllowedHost::web("pypi.org")]);
        egress(network, &[PRIVATE], &packages, &ingest)
    }

    fn of_route(
        network: &WorkspaceNetwork,
        listed: &[(&str, Option<u16>)],
        packages: bool,
    ) -> Result<Egress, HostNotAllowed> {
        let route = RequestedBy::Route {
            attempt: attempt(),
            routes: BTreeSet::from([ComputeRoute::SparkConnect]),
            packages,
        };
        egress(network, &[PRIVATE], &allowed(listed), &route)
    }

    #[test]
    fn an_ingest_reaches_the_hosts_of_its_manifest_and_no_other() {
        let to = [("API.example.com", 443), ("files.example.com", 8443)];
        let only = Ok(Egress::Allowlist(allowed(&[
            ("api.example.com", Some(443)),
            ("files.example.com", Some(8443)),
        ])));
        for network in [
            WorkspaceNetwork::Open,
            hosts(&[
                ("pypi.org", None),
                ("api.example.com", None),
                ("Files.example.com", Some(8443)),
            ]),
        ] {
            assert_eq!(of_ingest(&network, &to), only, "{network:?}");
        }
        assert_eq!(
            of_ingest(&WorkspaceNetwork::Open, &[]),
            Ok(Egress::Allowlist(BTreeSet::new()))
        );
    }

    #[test]
    fn an_ingest_with_one_host_outside_the_setting_is_refused() {
        let to = [("api.example.com", 443), ("files.example.com", 8443)];
        for (network, host, port) in [
            (WorkspaceNetwork::Trial, "api.example.com", 443),
            (
                hosts(&[("api.example.com", None)]),
                "files.example.com",
                8443,
            ),
            (
                hosts(&[("api.example.com", None), ("files.example.com", None)]),
                "files.example.com",
                8443,
            ),
        ] {
            let host = host.to_owned();
            assert_eq!(
                of_ingest(&network, &to),
                Err(HostNotAllowed { host, port }),
                "{network:?}"
            );
        }
    }

    #[test]
    fn a_route_reaches_nothing_outside_unless_an_admin_listed_it() {
        let nothing = Ok(Egress::Allowlist(BTreeSet::new()));
        let web = hosts(&[("pypi.org", None)]);
        let listed = [("pypi.org", None)];
        for network in [&WorkspaceNetwork::Open, &web, &WorkspaceNetwork::Trial] {
            assert_eq!(of_route(network, &[], true), nothing, "{network:?}");
            assert_eq!(of_route(network, &listed, false), nothing, "{network:?}");
        }
        assert_eq!(of_route(&WorkspaceNetwork::Trial, &listed, true), nothing);
    }

    #[test]
    fn a_package_host_never_widens_the_setting_nor_the_setting_the_list() {
        for (listed, setting, both) in [
            (None, None, Some(None)),
            (None, Some(443), Some(Some(443))),
            (Some(443), None, Some(Some(443))),
            (Some(8443), Some(8443), Some(Some(8443))),
            (None, Some(8443), None),
            (Some(8443), None, None),
            (Some(8443), Some(443), None),
        ] {
            assert_eq!(
                of_route(
                    &hosts(&[("PyPI.org", setting), ("example.com", None)]),
                    &[("pypi.ORG", listed), ("other.org", listed)],
                    true
                ),
                Ok(Egress::Allowlist(
                    both.map(|port| AllowedHost {
                        name: "pypi.org".to_owned(),
                        port
                    })
                    .into_iter()
                    .collect()
                )),
                "{listed:?} {setting:?}"
            );
        }
        let listed = [("pypi.org", None), ("packages.example.com", Some(8443))];
        assert_eq!(
            of_route(&WorkspaceNetwork::Open, &listed, true),
            Ok(Egress::Allowlist(allowed(&listed)))
        );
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
