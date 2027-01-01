// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! A list of allowed hosts as a workspace setting keeps it: `[{"name": "pypi.org", "port": null}]`. What writes the
//! setting and what makes a sandbox from it both read it with [`AllowedHost::list`], so a list that was stored is one
//! a [`SandboxSpec`](crate::SandboxSpec) takes.

use std::collections::BTreeSet;

use serde_json::Value;

use crate::AllowedHost;
use crate::spec::is_host_name;

/// Why a value is no list of allowed hosts. A host is named by its place in the list, from 1.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum HostListProblem {
    /// Not a list.
    #[error("a list of hosts, each {{\"name\": \"pypi.org\", \"port\": null}}")]
    NotAList,
    /// More hosts than [`AllowedHost::MAX_LISTED`].
    #[error("at most {} hosts", AllowedHost::MAX_LISTED)]
    TooMany,
    /// A host that is not an object of a `name` and, if it has one, a `port`.
    #[error("host {0} is not an object with a name and an optional port")]
    Shape(usize),
    /// A name that is not a plain lower-case host name.
    #[error(
        "the name of host {0} is not an exact host name in lower case (no wildcard, address, scheme or port)"
    )]
    Name(usize),
    /// A port that is neither `null` nor a number from 1 to 65535.
    #[error("the port of host {0} is not a whole number from 1 to 65535, or null")]
    Port(usize),
    /// A host that is in the list already, with the same port.
    #[error("host {0} is in the list twice")]
    Twice(usize),
}

impl AllowedHost {
    /// How many hosts [`list`](Self::list) takes.
    pub const MAX_LISTED: usize = 100;

    /// Reads a list of hosts. An empty one is a list of none.
    ///
    /// # Errors
    /// [`HostListProblem`] for the first host that is wrong, or for the whole.
    pub fn list(value: &Value) -> Result<BTreeSet<Self>, HostListProblem> {
        let items = value.as_array().ok_or(HostListProblem::NotAList)?;
        if items.len() > Self::MAX_LISTED {
            return Err(HostListProblem::TooMany);
        }
        let mut hosts = BTreeSet::new();
        for (place, item) in (1..).zip(items) {
            if !hosts.insert(Self::listed(place, item)?) {
                return Err(HostListProblem::Twice(place));
            }
        }
        Ok(hosts)
    }

    fn listed(place: usize, item: &Value) -> Result<Self, HostListProblem> {
        let shape = HostListProblem::Shape(place);
        let Some(fields) = item.as_object() else {
            return Err(shape);
        };
        // A field nobody reads would be a limit its writer believes in.
        if fields.keys().any(|k| k != "name" && k != "port") {
            return Err(shape);
        }
        let Some(name) = fields.get("name").and_then(Value::as_str) else {
            return Err(shape);
        };
        if !is_host_name(name) {
            return Err(HostListProblem::Name(place));
        }
        let port = match fields.get("port") {
            None | Some(Value::Null) => None,
            Some(port) => Some(
                port.as_u64()
                    .and_then(|port| u16::try_from(port).ok())
                    .filter(|port| *port != 0)
                    .ok_or(HostListProblem::Port(place))?,
            ),
        };
        Ok(Self {
            name: name.to_owned(),
            port,
        })
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn a_list_is_read_with_and_without_ports() {
        assert_eq!(AllowedHost::list(&json!([])), Ok(BTreeSet::new()));
        assert_eq!(
            AllowedHost::list(&json!([
                {"name": "pypi.org"},
                {"name": "files.pythonhosted.org", "port": null},
                {"name": "packages.example.com", "port": 8443},
                {"name": "packages.example.com", "port": 65535},
            ])),
            Ok(BTreeSet::from([
                AllowedHost::web("pypi.org"),
                AllowedHost::web("files.pythonhosted.org"),
                AllowedHost {
                    name: "packages.example.com".to_owned(),
                    port: Some(8443),
                },
                AllowedHost {
                    name: "packages.example.com".to_owned(),
                    port: Some(65535),
                },
            ]))
        );
    }

    #[test]
    fn the_first_wrong_host_is_named_by_its_place() {
        use HostListProblem::{Name, NotAList, Port, Shape, Twice};
        let after_one = |host: Value| AllowedHost::list(&json!([{"name": "pypi.org"}, host]));
        for value in [json!(null), json!("pypi.org"), json!({"name": "pypi.org"})] {
            assert_eq!(AllowedHost::list(&value), Err(NotAList), "{value}");
        }
        for host in [
            json!("pypi.org"),
            json!({}),
            json!({"name": null}),
            json!({"port": 443}),
            json!({"name": "a.example", "ports": [443]}),
        ] {
            assert_eq!(after_one(host.clone()), Err(Shape(2)), "{host}");
        }
        for name in [
            "",
            "PyPI.org",
            "*.pypi.org",
            "https://pypi.org",
            "pypi.org:443",
            "pypi.org/simple",
            "pypi.org.",
            "10.0.0.1",
            "[::1]",
            "user@pypi.org",
        ] {
            assert_eq!(after_one(json!({"name": name})), Err(Name(2)), "{name}");
        }
        for port in [json!(0), json!(65536), json!(-1), json!(1.5), json!("443")] {
            let host = json!({"name": "a.example", "port": port});
            assert_eq!(after_one(host.clone()), Err(Port(2)), "{host}");
        }
        assert_eq!(
            after_one(json!({"name": "pypi.org", "port": null})),
            Err(Twice(2))
        );
    }

    #[test]
    fn a_list_has_an_upper_bound() {
        let of = |n: usize| {
            let hosts: Vec<_> = (0..n)
                .map(|i| json!({"name": format!("h{i}.example")}))
                .collect();
            AllowedHost::list(&Value::Array(hosts))
        };
        assert_eq!(
            of(AllowedHost::MAX_LISTED).map(|hosts| hosts.len()),
            Ok(AllowedHost::MAX_LISTED)
        );
        assert_eq!(
            of(AllowedHost::MAX_LISTED + 1),
            Err(HostListProblem::TooMany)
        );
    }
}
