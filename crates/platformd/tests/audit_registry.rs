// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The registry of audit actions against every route of the platform: each entry that makes a record names a
//! registered action, the action names that operation, and it names no operation that does not exist.

use std::collections::{BTreeMap, BTreeSet};

use krishiv_platform_api::denials::OBJECT_PARAMS;
use krishiv_platform_api::{Audit, RouteEntry};
use krishiv_platform_types::{AUDIT_ACTIONS, audit_action};

/// Every entry of the platform and of the public listener, once each.
fn all_entries() -> Vec<&'static RouteEntry> {
    let mut seen = BTreeSet::new();
    platformd::entries()
        .into_iter()
        .chain(platformd::serve::public_entries())
        .filter(|e| seen.insert((e.method.to_string(), e.path)))
        .collect()
}

/// The action of an entry that makes a record, and whether it is an audited read.
fn recorded(entry: &RouteEntry) -> Option<(&'static str, bool)> {
    match entry.makes() {
        Audit::ReadNotRecorded => None,
        Audit::Action(action) => Some((action, false)),
        Audit::AuditedRead(action) => Some((action, true)),
    }
}

#[test]
fn every_recorded_route_is_in_the_registry() {
    let mut problems = Vec::new();
    for entry in all_entries() {
        let Some((action, audited_read)) = recorded(entry) else {
            continue;
        };
        let operation = entry.doc.map(|d| d.operation_id);
        let what = format!("{action}\t{operation:?}\t{} {}", entry.method, entry.path);
        match audit_action(action) {
            None => problems.push(format!("not registered\t{what}")),
            Some(a) if a.audited_read != audited_read => {
                problems.push(format!("`audited_read` differs\t{what}"));
            }
            Some(a) if operation.is_some_and(|o| !a.operations.contains(&o)) => {
                problems.push(format!("operation not named\t{what}"));
            }
            Some(_) => {}
        }
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

#[test]
fn the_registry_names_only_operations_that_make_the_action() {
    let routes: BTreeMap<&str, &str> = all_entries()
        .into_iter()
        .filter_map(|e| Some((e.doc?.operation_id, recorded(e)?.0)))
        .collect();
    let mut problems: Vec<String> = AUDIT_ACTIONS
        .iter()
        .flat_map(|a| a.operations.iter().map(move |o| (a.action, *o)))
        .filter(|(_, operation)| !NOT_SERVED_YET.contains(operation))
        .filter(|(action, operation)| routes.get(operation) != Some(action))
        .map(|(action, operation)| format!("{action}: `{operation}` is no route that makes it"))
        .collect();
    problems.extend(
        NOT_SERVED_YET
            .iter()
            .filter(|operation| routes.contains_key(*operation))
            .map(|operation| {
                format!("`{operation}` is served now: take it out of `NOT_SERVED_YET`")
            }),
    );
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

/// Registered operations whose routes are written but that `serve` does not mount yet, so this test cannot see them:
/// the projects routes (`krishiv-platform-projects`), whose own route tests hold their records. The list only shrinks.
/// Whoever mounts them takes the entry out of this list and adds the routes' new path parameters to `OBJECT_PARAMS`
/// (or, for a secret, to `SECRET_PARAMS`) where a recorded route has them.
const NOT_SERVED_YET: [&str; 1] = ["get_project_deployment_bundle"];

/// The path parameters whose value no denied record may hold: a code is a secret, and a file's path is text of the
/// caller's, so the record names its volume.
const SECRET_PARAMS: [&str; 3] = ["code", "path", "user_code"];

#[test]
fn every_path_parameter_is_an_object_a_denied_record_may_name_or_a_secret() {
    let problems: Vec<String> = all_entries()
        .into_iter()
        .filter(|e| !matches!(e.makes(), Audit::ReadNotRecorded))
        .flat_map(|e| {
            e.path
                .split('{')
                .skip(1)
                .filter_map(|rest| rest.split_once('}').map(|(name, _)| name))
                .filter(|name| {
                    OBJECT_PARAMS.iter().any(|(param, _)| param == name)
                        == SECRET_PARAMS.contains(name)
                })
                .map(move |name| format!("{name}\t{} {}", e.method, e.path))
        })
        .collect();
    assert!(
        problems.is_empty(),
        "add these to `OBJECT_PARAMS` or, for a secret, to `SECRET_PARAMS`:\n{}",
        problems.join("\n")
    );
}
