// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Product analytics events (FA-1 E1) as the code declares them. [`REGISTRY`] is the only way to add an event or a
//! property: a property not declared there, or a value outside its closed list, is refused.
//!
//! An event never holds a name, an email, an address, free text, SQL, a table name or a cell value. People and
//! sessions are opaque keyed hashes made by the emitter; a route is a template.

use std::collections::BTreeMap;

use jiff::Timestamp;
use serde::{Serialize, Serializer};
use uuid::Uuid;

/// The version of [`ProductEvent`]'s shape.
pub const SCHEMA_VERSION: u32 = 1;

/// The values a property may hold.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PropValues {
    /// One of a closed list.
    OneOf(&'static [&'static str]),
    /// A whole number, as 1 to 18 ASCII digits.
    Number,
}

/// A property an event may carry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PropDef {
    /// Its key.
    pub key: &'static str,
    /// Its values.
    pub values: PropValues,
}

/// An event the code declares.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EventDef {
    /// Its name, `area.action`.
    pub name: &'static str,
    /// The console may send it to the beacon route; every other event is made by the server only.
    pub beacon: bool,
    /// The properties it may carry, each of them optional.
    pub props: &'static [PropDef],
}

/// The events of this build.
pub const REGISTRY: &[EventDef] = &[
    EventDef {
        name: "api.request",
        beacon: false,
        props: &[],
    },
    EventDef {
        name: "console.page_view",
        beacon: true,
        props: &[],
    },
    EventDef {
        name: "dashboard.viewed",
        beacon: true,
        props: &[],
    },
    EventDef {
        name: "flag.changed",
        beacon: false,
        props: &[PropDef {
            key: "change",
            values: PropValues::OneOf(&["updated", "removed", "rule_set", "rule_removed"]),
        }],
    },
];

/// Why an event is refused. It never repeats what the sender gave.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum EventRefused {
    /// No event of that name.
    #[error("the event is not declared")]
    Event,
    /// A property the event does not declare.
    #[error("a property is not declared for the event")]
    Property,
    /// A value outside what the property declares.
    #[error("a property value is not allowed")]
    Value,
}

/// The declaration of `name`, when every property of `props` is one it declares with a value it allows.
///
/// # Errors
/// What is not declared.
pub fn check(
    name: &str,
    props: &BTreeMap<String, String>,
) -> Result<&'static EventDef, EventRefused> {
    check_with(&[], name, props)
}

/// [`check`] over [`REGISTRY`] and the events `plugins`, which plug-ins declare.
///
/// # Errors
/// As [`check`].
pub fn check_with(
    plugins: &[&'static EventDef],
    name: &str,
    props: &BTreeMap<String, String>,
) -> Result<&'static EventDef, EventRefused> {
    let event = REGISTRY
        .iter()
        .chain(plugins.iter().copied())
        .find(|event| event.name == name)
        .ok_or(EventRefused::Event)?;
    for (key, value) in props {
        let prop = event
            .props
            .iter()
            .find(|prop| prop.key == key)
            .ok_or(EventRefused::Property)?;
        if !prop.values.allows(value) {
            return Err(EventRefused::Value);
        }
    }
    Ok(event)
}

/// The route templates of the console's pages: the folder of each `+page.svelte`, without route groups, with `{name}`
/// for `[name]`. A test holds the list equal to the console's folders.
const CONSOLE_ROUTES: &[&str] = &[
    "/",
    "/authorize",
    "/device",
    "/enrol",
    "/invite/{code}",
    "/login",
    "/me",
    "/me/tokens",
    "/org",
    "/org/agents",
    "/org/agents/{agent}",
    "/org/audit",
    "/org/flags",
    "/org/flags/{flag}",
    "/org/people",
    "/org/people/{person}",
    "/org/quotas",
    "/org/service-principals",
    "/org/service-principals/{service_principal}",
    "/org/settings",
    "/org/sign-in",
    "/org/system",
    "/org/system/backups",
    "/org/teams",
    "/org/teams/{team}",
    "/org/workspaces",
    "/org/workspaces/{ws}",
    "/setup/{code}",
    "/w/{ws}",
    "/w/{ws}/access",
    "/w/{ws}/access/{principal}",
    "/w/{ws}/activity",
    "/w/{ws}/alerts",
    "/w/{ws}/alerts/new",
    "/w/{ws}/alerts/{alert}",
    "/w/{ws}/alerts/{alert}/edit",
    "/w/{ws}/approvals",
    "/w/{ws}/approvals/{proposal}",
    "/w/{ws}/audit",
    "/w/{ws}/catalog",
    "/w/{ws}/catalog/__connect",
    "/w/{ws}/catalog/__connections/{connection}",
    "/w/{ws}/catalog/__connections/{connection}/edit",
    "/w/{ws}/catalog/__database/{...path}",
    "/w/{ws}/catalog/{...path}",
    "/w/{ws}/computes",
    "/w/{ws}/computes/new",
    "/w/{ws}/computes/{compute}",
    "/w/{ws}/computes/{compute}/edit",
    "/w/{ws}/dashboards",
    "/w/{ws}/dashboards/{dashboard}",
    "/w/{ws}/dashboards/{dashboard}/edit",
    "/w/{ws}/files/access-requests",
    "/w/{ws}/files/results/{share}",
    "/w/{ws}/files/shared-by-me",
    "/w/{ws}/files/shared-with-me",
    "/w/{ws}/files/{...volume}",
    "/w/{ws}/jobs",
    "/w/{ws}/jobs/new",
    "/w/{ws}/jobs/schedule",
    "/w/{ws}/jobs/{job}",
    "/w/{ws}/jobs/{job}/compare",
    "/w/{ws}/jobs/{job}/edit",
    "/w/{ws}/jobs/{job}/runs/{run}",
    "/w/{ws}/monitoring",
    "/w/{ws}/notebooks/{file}",
    "/w/{ws}/onboarding",
    "/w/{ws}/pipelines",
    "/w/{ws}/pipelines/{pipeline}",
    "/w/{ws}/pipelines/{pipeline}/edit",
    "/w/{ws}/pipelines/{pipeline}/runs/{run}",
    "/w/{ws}/projects",
    "/w/{ws}/projects/{project}/targets/{target}",
    "/w/{ws}/projects/{project}/targets/{target}/deployments/{deployment}",
    "/w/{ws}/projects/{project}/targets/{target}/drift",
    "/w/{ws}/queries",
    "/w/{ws}/queries/{id}",
    "/w/{ws}/runs",
    "/w/{ws}/settings",
    "/w/{ws}/settings/compute-policies",
    "/w/{ws}/settings/secrets",
    "/w/{ws}/settings/tags",
    "/w/{ws}/settings/tags/{tag}",
    "/w/{ws}/settings/webhooks",
    "/w/{ws}/sql/{...file}",
    "/w/{ws}/usage",
    "/w/{ws}/usage/budgets",
];

/// Whether `route` is the template of a console page. A form check is not enough: a catalog path or a file name can
/// have the form of a template, so anything not on the list is refused.
#[must_use]
pub fn is_console_route(route: &str) -> bool {
    CONSOLE_ROUTES.binary_search(&route).is_ok()
}

/// Where an event came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Source {
    /// The web console.
    Console,
    /// The HTTP API.
    Api,
    /// The command line.
    Cli,
    /// A client library.
    Sdk,
    /// The MCP server.
    Mcp,
}

/// What kind of caller an event's actor is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ActorKind {
    /// A person signed in.
    Person,
    /// A service principal.
    Service,
    /// A token.
    Token,
}

/// One event, a row of `system.product_events`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ProductEvent {
    /// A `UUIDv7`; a loader drops a second row with the same one.
    #[serde(serialize_with = "hyphenated")]
    pub event_id: Uuid,
    /// When it happened.
    #[serde(serialize_with = "micros")]
    pub occurred_at: Timestamp,
    /// When the server took it.
    #[serde(serialize_with = "micros")]
    pub received_at: Timestamp,
    /// The name, from [`REGISTRY`].
    pub event: &'static str,
    /// Where it came from.
    pub source: Source,
    /// The organization.
    pub org_id: String,
    /// The workspace, when the event has one.
    pub workspace_id: Option<String>,
    /// A keyed hash of the principal's id; the key never leaves the install.
    pub actor: String,
    /// What kind of principal.
    pub actor_kind: ActorKind,
    /// A keyed hash of the console session's id; none for an API call.
    pub session: Option<String>,
    /// The route template, never a path or a query.
    pub route: Option<String>,
    /// The response status of an `api.request`.
    pub status: Option<u16>,
    /// The duration of an `api.request`.
    pub duration_ms: Option<u64>,
    /// The client's version.
    pub client_version: Option<String>,
    /// The declared properties.
    pub props: BTreeMap<String, String>,
    /// [`SCHEMA_VERSION`].
    pub schema_version: u32,
}

fn hyphenated<S: Serializer>(id: &Uuid, to: S) -> Result<S::Ok, S::Error> {
    to.collect_str(&id.hyphenated())
}

fn micros<S: Serializer>(at: &Timestamp, to: S) -> Result<S::Ok, S::Error> {
    to.collect_str(&format_args!("{at:.6}"))
}

impl PropValues {
    /// Whether `value` is allowed.
    #[must_use]
    pub fn allows(self, value: &str) -> bool {
        match self {
            Self::OneOf(values) => values.contains(&value),
            Self::Number => {
                (1..=18).contains(&value.len()) && value.bytes().all(|byte| byte.is_ascii_digit())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn props(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect()
    }

    fn name_of(name: &str, given: &[(&str, &str)]) -> Result<&'static str, EventRefused> {
        check(name, &props(given)).map(|event| event.name)
    }

    #[test]
    fn only_a_declared_event_with_declared_values_is_taken() {
        assert_eq!(
            name_of("flag.changed", &[("change", "removed")]),
            Ok("flag.changed")
        );
        assert_eq!(name_of("flag.changed", &[]), Ok("flag.changed"));
        assert_eq!(name_of("query.text", &[]), Err(EventRefused::Event));
        assert_eq!(
            name_of("console.page_view", &[("title", "Payroll")]),
            Err(EventRefused::Property)
        );
        assert_eq!(
            name_of("flag.changed", &[("change", "select 1")]),
            Err(EventRefused::Value)
        );
    }

    #[test]
    fn a_number_is_digits_only() {
        let number = PropValues::Number;
        assert!(number.allows("0"));
        assert!(number.allows("123456789012345678"));
        for bad in ["", "-1", "1.5", "1e3", "ten", "1234567890123456789"] {
            assert!(!number.allows(bad), "{bad}");
        }
    }

    #[test]
    fn a_console_route_is_on_the_list() {
        for good in [
            "/w/{ws}/catalog/{...path}",
            "/w/{ws}/catalog/__database/{...path}",
            "/org/service-principals/{service_principal}",
        ] {
            assert!(is_console_route(good), "{good}");
        }
        for bad in [
            "",
            "/w/ws_3f9k2m/usage",
            "/w/{ws}/catalog/main/sales/payroll",
            "/ann-smith-resigned",
            "/w/{ws}/usage?q=salary",
            "/w/{ws}/usage/",
        ] {
            assert!(!is_console_route(bad), "{bad}");
        }
    }

    #[test]
    fn the_list_is_the_console_pages() -> std::io::Result<()> {
        fn pages(dir: &std::path::Path, route: &str, out: &mut Vec<String>) -> std::io::Result<()> {
            for entry in std::fs::read_dir(dir)? {
                let entry = entry?;
                let name = entry.file_name().to_string_lossy().into_owned();
                if entry.path().is_dir() {
                    let below = if name.starts_with('(') {
                        route.to_owned()
                    } else {
                        format!("{route}/{}", name.replace('[', "{").replace(']', "}"))
                    };
                    pages(&entry.path(), &below, out)?;
                } else if name == "+page.svelte" {
                    out.push(if route.is_empty() {
                        "/".to_owned()
                    } else {
                        route.to_owned()
                    });
                }
            }
            Ok(())
        }
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../ui/apps/console/src/routes");
        let mut found = Vec::new();
        pages(&root, "", &mut found)?;
        found.sort_unstable();
        assert_eq!(found, CONSOLE_ROUTES);
        Ok(())
    }

    #[test]
    fn every_declaration_is_well_formed() {
        for (i, event) in REGISTRY.iter().enumerate() {
            let name = event.name;
            assert!(
                name.bytes()
                    .all(|b| b.is_ascii_lowercase() || b"_.".contains(&b)),
                "{name}"
            );
            assert!(
                REGISTRY.iter().skip(i + 1).all(|e| e.name != name),
                "{name}"
            );
            for prop in event.props {
                if let PropValues::OneOf(values) = prop.values {
                    assert!(!values.is_empty(), "{name}.{}", prop.key);
                }
            }
        }
    }

    #[test]
    fn a_row_is_written_with_microseconds_and_the_columns_names() -> Result<(), serde_json::Error> {
        let at = Timestamp::constant(1_800_000_000, 5_000);
        let row = ProductEvent {
            event_id: Uuid::nil(),
            occurred_at: at,
            received_at: at,
            event: "api.request",
            source: Source::Api,
            org_id: "org_a".to_owned(),
            workspace_id: None,
            actor: "ab".to_owned(),
            actor_kind: ActorKind::Service,
            session: None,
            route: Some("/api/v1/version".to_owned()),
            status: Some(200),
            duration_ms: Some(3),
            client_version: None,
            props: BTreeMap::new(),
            schema_version: SCHEMA_VERSION,
        };
        assert_eq!(
            serde_json::to_value(&row)?,
            serde_json::json!({
                "event_id": "00000000-0000-0000-0000-000000000000",
                "occurred_at": "2027-01-15T08:00:00.000005Z",
                "received_at": "2027-01-15T08:00:00.000005Z",
                "event": "api.request",
                "source": "api",
                "org_id": "org_a",
                "workspace_id": null,
                "actor": "ab",
                "actor_kind": "service",
                "session": null,
                "route": "/api/v1/version",
                "status": 200,
                "duration_ms": 3,
                "client_version": null,
                "props": {},
                "schema_version": 1,
            })
        );
        Ok(())
    }
}
