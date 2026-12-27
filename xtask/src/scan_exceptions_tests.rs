// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The answers the release's API scan accepts beyond Schemathesis's own list (`schemathesis.toml`), against
//! `openapi.json`: `400` for each operation that takes a `page_token`, `412` for `If-Match`, `422` for
//! `Idempotency-Key`, and nothing else but the operations in [`BAD_REQUEST`].

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde::Deserialize;
use serde_json::{Value, json};

use crate::idempotency::{METHODS, is_parameter, parameters};

/// What `positive_data_acceptance` accepts when nothing is configured (Schemathesis 4.35.3).
const DEFAULT: [&str; 8] = ["2xx", "3xx", "401", "403", "404", "409", "429", "5xx"];

/// A parameter whose made-up value no schema can rule out, and the answer that refuses it.
const REFUSALS: [(&str, &str, &str); 3] = [
    ("query", "page_token", "400"),
    ("header", "If-Match", "412"),
    ("header", "Idempotency-Key", "422"),
];

/// The operations that accept a `400` for another reason than a `page_token`. Each is an owner decision
/// (`schemathesis.toml` says which): do not add one without asking.
const BAD_REQUEST: [&str; 16] = [
    "GET /api/v1/auth/authorize",
    "GET /api/v1/me/client-consent",
    "PATCH /api/v1/me",
    "PATCH /api/v1/org",
    "POST /api/v1/auth/clients",
    "POST /api/v1/auth/token",
    "POST /api/v1/me/client-consent",
    "POST /api/v1/me/credentials/passkey:begin",
    "POST /api/v1/me/credentials/passkey:finish",
    "POST /api/v1/me/credentials/recovery:regenerate",
    "POST /api/v1/me/device-requests/{user_code}:approve",
    "POST /api/v1/me/device-requests/{user_code}:deny",
    "POST /api/v1/me/sessions:revoke-all",
    "POST /api/v1/me/tokens",
    "POST /api/v1/org/operations/{op}:cancel",
    "POST /api/v1/org/workspaces",
];

/// `schemathesis.toml`. An unknown key is refused: it could widen an exception this test does not read.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Settings {
    operations: Vec<Entry>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
struct Entry {
    include_name: Names,
    checks: Checks,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Names {
    One(String),
    Many(Vec<String>),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Checks {
    positive_data_acceptance: Acceptance,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
struct Acceptance {
    expected_statuses: BTreeSet<String>,
}

/// The answers each operation accepts beyond [`DEFAULT`].
type Extra = BTreeMap<String, BTreeSet<String>>;

/// What `openapi.json` and [`BAD_REQUEST`] ask for.
fn wanted(document: &Value, bad_request: &[&str]) -> Result<Extra, String> {
    let paths = document["paths"].as_object().ok_or("no paths")?;
    let mut out = Extra::new();
    for (path, item) in paths {
        for method in METHODS {
            let Some(operation) = item.get(*method) else {
                continue;
            };
            let name = format!("{} {path}", method.to_uppercase());
            let taken = parameters(document, item, operation)?;
            let mut extra: BTreeSet<String> = REFUSALS
                .iter()
                .filter(|(place, parameter, _)| {
                    taken.iter().any(|p| is_parameter(p, place, parameter))
                })
                .map(|(_, _, status)| (*status).to_owned())
                .collect();
            if bad_request.contains(&name.as_str()) {
                extra.insert("400".to_owned());
            }
            if !extra.is_empty() {
                out.insert(name, extra);
            }
        }
    }
    Ok(out)
}

/// What `schemathesis.toml` accepts, and an error for an operation in two entries: Schemathesis would use one
/// entry's list and leave the other's out.
fn accepted(source: &str) -> Result<Extra, String> {
    let settings: Settings = toml::from_str(source).map_err(|e| e.to_string())?;
    let mut out = Extra::new();
    for entry in settings.operations {
        let mut statuses = entry.checks.positive_data_acceptance.expected_statuses;
        for status in DEFAULT {
            if !statuses.remove(status) {
                return Err(format!("an entry leaves out the default `{status}`"));
            }
        }
        let names = match entry.include_name {
            Names::One(name) => vec![name],
            Names::Many(names) => names,
        };
        for name in names {
            if out.insert(name.clone(), statuses.clone()).is_some() {
                return Err(format!("{name} is listed twice"));
            }
        }
    }
    Ok(out)
}

/// One line for each operation the two disagree on.
fn differences(wanted: &Extra, accepted: &Extra) -> Vec<String> {
    let names: BTreeSet<&String> = wanted.keys().chain(accepted.keys()).collect();
    names
        .into_iter()
        .filter(|name| wanted.get(*name) != accepted.get(*name))
        .map(|name| {
            let show = |extra: &Extra| {
                extra.get(name).map_or_else(
                    || "nothing".to_owned(),
                    |s| s.iter().cloned().collect::<Vec<_>>().join(", "),
                )
            };
            format!(
                "{name}: openapi.json asks for {}, schemathesis.toml accepts {}",
                show(wanted),
                show(accepted)
            )
        })
        .collect()
}

#[test]
fn the_scan_accepts_exactly_the_refusals_openapi_json_gives_cause_for() -> Result<(), String> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let read =
        |file: &str| std::fs::read_to_string(root.join(file)).map_err(|e| format!("{file}: {e}"));
    let document: Value =
        serde_json::from_str(&read("openapi.json")?).map_err(|e| format!("openapi.json: {e}"))?;
    let wanted = wanted(&document, &BAD_REQUEST)?;
    // An operation that is gone from `openapi.json` leaves the list above too.
    for name in BAD_REQUEST {
        assert!(wanted.contains_key(name), "{name} is not in openapi.json");
    }
    let differences = differences(&wanted, &accepted(&read("schemathesis.toml")?)?);
    assert!(
        differences.is_empty(),
        "schemathesis.toml:\n{}",
        differences.join("\n")
    );
    Ok(())
}

/// An entry that accepts `extra` beyond the default for `names`.
fn entry(names: &[&str], extra: &[&str]) -> String {
    let statuses: Vec<&str> = DEFAULT.iter().chain(extra).copied().collect();
    format!(
        "[[operations]]\ninclude-name = {names:?}\nchecks.positive_data_acceptance.expected-statuses = {statuses:?}\n"
    )
}

#[test]
fn a_missing_a_needless_and_a_wrong_exception_are_each_reported() -> Result<(), String> {
    let document = json!({
        "components": {"parameters": {"Match": {"name": "if-match", "in": "header"}}},
        "paths": {
            "/a": {"get": {"parameters": [{"name": "page_token", "in": "query"}]}},
            "/b": {
                "parameters": [{"$ref": "#/components/parameters/Match"}],
                "post": {"parameters": [{"name": "Idempotency-Key", "in": "header"}]},
            },
            "/c": {"get": {"parameters": [{"name": "page_token", "in": "header"}]}},
            "/d": {"post": {}},
        },
    });
    let wanted = wanted(&document, &["POST /d"])?;
    let right = [
        entry(&["GET /a", "POST /d"], &["400"]),
        entry(&["POST /b"], &["412", "422"]),
    ]
    .concat();
    assert_eq!(
        differences(&wanted, &accepted(&right)?),
        Vec::<String>::new()
    );
    let wrong = [
        entry(&["GET /a", "GET /c"], &["400"]),
        entry(&["POST /b"], &["412"]),
    ]
    .concat();
    assert_eq!(
        differences(&wanted, &accepted(&wrong)?),
        [
            "GET /c: openapi.json asks for nothing, schemathesis.toml accepts 400",
            "POST /b: openapi.json asks for 412, 422, schemathesis.toml accepts 412",
            "POST /d: openapi.json asks for 400, schemathesis.toml accepts nothing",
        ]
    );
    Ok(())
}

#[test]
fn an_operation_in_two_entries_and_a_setting_this_test_does_not_read_are_refused() {
    let one = entry(&["GET /a"], &["400"]);
    let two = [one.as_str(), &entry(&["GET /a"], &["412"])].concat();
    assert_eq!(accepted(&two), Err("GET /a is listed twice".to_owned()));
    let off = format!("{one}checks.not_a_server_error.enabled = false\n");
    assert!(accepted(&off).is_err_and(|e| e.contains("not_a_server_error")));
    let short = one.replace("\"401\", ", "");
    assert_eq!(
        accepted(&short),
        Err("an entry leaves out the default `401`".to_owned())
    );
}
