// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The committed documents are current (`api.md` section 6 row 4, first half): `openapi.json` and
//! `openapi.internal.json` at the repository root are what the frame's generator writes from the platform's
//! assembled route table today. A change to a route entry or an API type that changes either file fails here
//! until the file is regenerated:
//!
//! ```text
//! KRISHIV_PLATFORM_BLESS=1 cargo nextest run -p platformd --test openapi
//! ```
//!
//! The generator's own rules are tested in `krishiv-platform-api`'s `tests/openapi.rs`.

use std::collections::BTreeMap;
use std::path::PathBuf;

use krishiv_platform_api::openapi::{Surface, document, document_text};

const BLESS: &str = "KRISHIV_PLATFORM_BLESS";

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn check(surface: Surface, file: &str) -> Result<(), String> {
    let table = platformd::route_table().map_err(|p| format!("{p:?}"))?;
    let text = document_text(&table, surface).map_err(|p| format!("{p:?}"))?;
    let path = root().join(file);
    if std::env::var_os(BLESS).is_some() {
        return std::fs::write(&path, text).map_err(|e| format!("{}: {e}", path.display()));
    }
    let committed =
        std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    if committed == text {
        return Ok(());
    }
    let differs = differences(&committed, &text)?;
    Err(format!(
        "{file} is not what the route table and the API types generate; regenerate it with \
         `{BLESS}=1 cargo nextest run -p platformd --test openapi` and commit it. What differs: {}. In a merge \
         queue run, the pull request that changed these must merge main and regenerate \
         (`.github/scripts/sync-main.sh`).",
        if differs.is_empty() {
            "the text outside the operations and schemas".to_owned()
        } else {
            differs.join(", ")
        }
    ))
}

/// The operations (`get /api/v1/me`) and schemas (`schema Me`) that differ between the committed document and the
/// generated one, so a stale file says which change it misses.
fn differences(committed: &str, generated: &str) -> Result<Vec<String>, String> {
    let parts = |text: &str| -> Result<BTreeMap<String, serde_json::Value>, String> {
        let doc: serde_json::Value = serde_json::from_str(text).map_err(|e| e.to_string())?;
        let mut parts = BTreeMap::new();
        for (path, item) in doc["paths"].as_object().into_iter().flatten() {
            for (method, op) in item.as_object().into_iter().flatten() {
                parts.insert(format!("{method} {path}"), op.clone());
            }
        }
        for (name, schema) in doc["components"]["schemas"]
            .as_object()
            .into_iter()
            .flatten()
        {
            parts.insert(format!("schema {name}"), schema.clone());
        }
        Ok(parts)
    };
    let (old, new) = (parts(committed)?, parts(generated)?);
    let mut out = Vec::new();
    for (name, part) in &new {
        match old.get(name) {
            None => out.push(format!("{name} (missing from the file)")),
            Some(before) if before != part => out.push(format!("{name} (changed)")),
            Some(_) => {}
        }
    }
    out.extend(
        old.keys()
            .filter(|name| !new.contains_key(*name))
            .map(|name| format!("{name} (only in the file)")),
    );
    Ok(out)
}

#[test]
fn a_stale_document_names_what_differs() -> Result<(), String> {
    let committed =
        r#"{"paths": {"/a": {"get": 1, "put": 1}}, "components": {"schemas": {"A": 1}}}"#;
    let generated = r#"{"paths": {"/a": {"get": 2}}, "components": {"schemas": {"A": 1, "B": 1}}}"#;
    let expected = [
        "get /a (changed)",
        "schema B (missing from the file)",
        "put /a (only in the file)",
    ];
    assert_eq!(differences(committed, generated)?, expected);
    assert!(differences(committed, committed)?.is_empty());
    Ok(())
}

#[test]
fn openapi_json_is_current() -> Result<(), String> {
    check(Surface::Public, "openapi.json")
}

#[test]
fn the_internal_document_is_current() -> Result<(), String> {
    check(Surface::Internal, "openapi.internal.json")
}

/// Every request body, and every object it names, refuses unknown fields (`api.md` section 1 item 2): a typo such
/// as `workspace` for `workspaces` must be a `400`, not a broader token minted with a `201`.
///
/// The two exceptions carry what an MCP client library sends, and their RFCs have a server ignore a field it does
/// not know: RFC 7591 section 2 for a registration, RFC 6749 section 3.1 for an authorization request, which the
/// consent page passes on unchanged.
#[test]
fn every_request_schema_refuses_unknown_fields() -> Result<(), String> {
    // Every entry, also one `serve` does not mount yet.
    let table = krishiv_platform_api::RouteTable::new(platformd::entries())
        .map_err(|p| format!("{p:?}"))?;
    let doc = document(&table, Surface::Public).map_err(|p| format!("{p:?}"))?;
    let schemas = &doc["components"]["schemas"];
    let mut todo = Vec::new();
    for (path, item) in doc["paths"].as_object().ok_or("no paths")? {
        for (method, op) in item.as_object().ok_or("a path is no object")? {
            if let Some(body) = op.pointer("/requestBody/content/application~1json/schema") {
                todo.push((format!("{method} {path}"), body.clone()));
            }
        }
    }
    let mut open = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    while let Some((at, schema)) = todo.pop() {
        if let Some(name) = schema["$ref"]
            .as_str()
            .and_then(|r| r.strip_prefix("#/components/schemas/"))
        {
            if seen.insert(name.to_owned()) {
                todo.push((format!("{at} -> {name}"), schemas[name].clone()));
            }
            continue;
        }
        if let Some(properties) = schema["properties"].as_object() {
            if schema["additionalProperties"] != serde_json::Value::Bool(false) {
                open.push(at.clone());
            }
            for (field, sub) in properties {
                todo.push((format!("{at}.{field}"), sub.clone()));
            }
        }
        for key in ["items", "allOf", "oneOf", "anyOf"] {
            match &schema[key] {
                serde_json::Value::Array(list) => {
                    todo.extend(list.iter().map(|s| (at.clone(), s.clone())))
                }
                serde_json::Value::Null => {}
                one => todo.push((at.clone(), one.clone())),
            }
        }
    }
    open.sort();
    // The whole list: an exception that is no longer open fails too.
    let expected = [
        "post /api/v1/auth/clients -> ClientRegistration",
        "post /api/v1/me/client-consent -> ClientDecision.request -> ClientRequest",
    ];
    if open == expected {
        Ok(())
    } else {
        Err(format!(
            "request schemas without `deny_unknown_fields`: {open:?}, expected only {expected:?}"
        ))
    }
}

/// The phase-1 routes of the identity, access and tenancy specs' API tables have route entries (SH1-1's done-when):
/// one line per route the specs name, as method and public path. The public document names the served ones only.
#[test]
fn the_specs_routes_are_documented() -> Result<(), String> {
    // Every entry, served or of a later phase: the published document names only what `serve` mounts.
    let table = krishiv_platform_api::RouteTable::new(platformd::entries())
        .map_err(|p| format!("{p:?}"))?;
    let doc = document(&table, Surface::Public).map_err(|p| format!("{p:?}"))?;
    let paths = doc["paths"].as_object().ok_or("no paths")?;
    let mut missing = Vec::new();
    for (method, path) in SPEC_ROUTES {
        if paths.get(*path).and_then(|p| p.get(*method)).is_none() {
            missing.push(format!("{method} {path}"));
        }
    }
    if missing.is_empty() {
        Ok(())
    } else {
        Err(format!("not in openapi.json: {missing:?}"))
    }
}

/// The identity and tenancy routes of phase 1, with the methods the spec gives; where it names a path
/// only, the methods SH1-1 chose. Not yet: `GET, PATCH /api/v1/me` (the frame refuses the bare path until
/// CORE-F's fix), `/api/v1/org/operations/{op}` (the frame's, API1-1), and `POST
/// /internal/compute/v1/access:check` (needs SES-E1a and the internal listeners, API1-5).
const SPEC_ROUTES: &[(&str, &str)] = &[
    ("get", "/api/v1/w/{ws}/me/capabilities"),
    ("post", "/api/v1/auth/setup"),
    ("post", "/api/v1/auth/password"),
    ("post", "/api/v1/auth/passkey:begin"),
    ("post", "/api/v1/auth/passkey:finish"),
    ("post", "/api/v1/auth/totp"),
    ("post", "/api/v1/auth/oidc/{provider}:begin"),
    ("get", "/api/v1/auth/oidc/{provider}/callback"),
    ("post", "/api/v1/auth/device"),
    ("post", "/api/v1/auth/token"),
    ("post", "/api/v1/auth/clients"),
    ("get", "/api/v1/auth/authorize"),
    ("post", "/api/v1/auth/sign-out"),
    ("get", "/api/v1/auth/methods"),
    ("get", "/api/v1/auth/invitations/{code}"),
    ("post", "/api/v1/auth/invitations/{code}:accept"),
    ("get", "/api/v1/auth/keys"),
    ("get", "/api/v1/limits"),
    ("get", "/api/v1/me"),
    ("patch", "/api/v1/me"),
    ("get", "/api/v1/me/tokens"),
    ("post", "/api/v1/me/tokens"),
    ("delete", "/api/v1/me/tokens/current"),
    ("delete", "/api/v1/me/tokens/{token}"),
    ("get", "/api/v1/me/sessions"),
    ("delete", "/api/v1/me/sessions/{session}"),
    ("post", "/api/v1/me/sessions:revoke-all"),
    ("get", "/api/v1/me/notices"),
    ("post", "/api/v1/me/notices/{notice}:dismiss"),
    ("get", "/api/v1/me/credentials"),
    ("delete", "/api/v1/me/credentials/{credential}"),
    ("post", "/api/v1/me/credentials/passkey:begin"),
    ("post", "/api/v1/me/credentials/passkey:finish"),
    ("post", "/api/v1/me/credentials/totp:begin"),
    ("post", "/api/v1/me/credentials/totp:finish"),
    ("get", "/api/v1/me/device-requests/{user_code}"),
    ("post", "/api/v1/me/device-requests/{user_code}:approve"),
    ("post", "/api/v1/me/device-requests/{user_code}:deny"),
    ("get", "/api/v1/me/client-consent"),
    ("post", "/api/v1/me/client-consent"),
    ("get", "/api/v1/org/people"),
    ("post", "/api/v1/org/people"),
    ("post", "/api/v1/org/people/{person}:deactivate"),
    ("post", "/api/v1/org/people/{person}:reactivate"),
    ("post", "/api/v1/org/people/{person}:reset-credentials"),
    ("get", "/api/v1/org/people/{person}/owned"),
    ("post", "/api/v1/org/people/{person}/sessions:revoke-all"),
    ("get", "/api/v1/org/teams"),
    ("get", "/api/v1/org/teams/{team}/members"),
    ("get", "/api/v1/org/service-principals"),
    (
        "get",
        "/api/v1/org/service-principals/{service_principal}/tokens",
    ),
    ("get", "/api/v1/org/agents"),
    ("post", "/api/v1/org/agents"),
    ("get", "/api/v1/org/agents/{agent}"),
    ("patch", "/api/v1/org/agents/{agent}"),
    ("delete", "/api/v1/org/agents/{agent}"),
    ("post", "/api/v1/org/agents/{agent}:transfer"),
    ("get", "/api/v1/org/agents/{agent}/credentials"),
    ("post", "/api/v1/org/agents/{agent}/credentials"),
    (
        "delete",
        "/api/v1/org/agents/{agent}/credentials/{credential}",
    ),
    ("get", "/api/v1/w/{ws}/agents"),
    ("post", "/api/v1/w/{ws}/agents"),
    ("delete", "/api/v1/w/{ws}/agents/{agent}"),
    ("get", "/api/v1/w/{ws}/agents/{agent}/limits"),
    ("put", "/api/v1/w/{ws}/agents/{agent}/limits"),
    ("get", "/api/v1/w/{ws}/settings/agents"),
    ("put", "/api/v1/w/{ws}/settings/agents"),
    ("get", "/api/v1/org/oidc-providers"),
    ("post", "/api/v1/org/oidc-providers/{provider}:test"),
    ("get", "/api/v1/org/role-bindings"),
    ("get", "/api/v1/org/grants"),
    ("delete", "/api/v1/org/mail"),
    ("get", "/api/v1/org/mail"),
    ("post", "/api/v1/org/mail:test"),
    ("put", "/api/v1/org/mail"),
    ("get", "/api/v1/org/settings/{key}"),
    ("put", "/api/v1/org/settings/{key}"),
    ("get", "/api/v1/w/{ws}/members"),
    ("get", "/api/v1/w/{ws}/role-bindings"),
    ("get", "/api/v1/w/{ws}/grants"),
    ("post", "/api/v1/w/{ws}/grants"),
    ("delete", "/api/v1/w/{ws}/grants"),
    ("post", "/api/v1/w/{ws}/access:explain"),
    ("get", "/api/v1/w/{ws}/principals"),
    ("get", "/api/v1/w/{ws}/shared"),
    ("post", "/api/v1/w/{ws}/computes/{compute}/tokens"),
    ("post", "/api/v1/w/{ws}/computes/{compute}/statement-tokens"),
    ("post", "/api/v1/w/{ws}/tickets"),
    ("get", "/api/v1/org"),
    ("patch", "/api/v1/org"),
    ("get", "/api/v1/org/workspaces"),
    ("post", "/api/v1/org/workspaces"),
    ("get", "/api/v1/org/workspaces/{ws}"),
    ("patch", "/api/v1/org/workspaces/{ws}"),
    ("delete", "/api/v1/org/workspaces/{ws}"),
    ("post", "/api/v1/org/workspaces/{ws}:restore"),
    ("post", "/api/v1/org/workspaces/{ws}:retry"),
    ("get", "/api/v1/w/{ws}/settings/{key}"),
    ("put", "/api/v1/w/{ws}/settings/{key}"),
];

/// Whether a schema reaches a `format: password` string, following `$ref`s.
fn reaches_secret(
    schema: &serde_json::Value,
    schemas: &serde_json::Value,
    seen: &mut std::collections::BTreeSet<String>,
) -> bool {
    if let Some(name) = schema["$ref"]
        .as_str()
        .and_then(|r| r.strip_prefix("#/components/schemas/"))
    {
        return seen.insert(name.to_owned()) && reaches_secret(&schemas[name], schemas, seen);
    }
    if schema["format"] == "password" {
        return true;
    }
    if let Some(properties) = schema["properties"].as_object()
        && properties
            .values()
            .any(|s| reaches_secret(s, schemas, seen))
    {
        return true;
    }
    ["items", "allOf", "oneOf", "anyOf", "additionalProperties"]
        .iter()
        .any(|key| match &schema[*key] {
            serde_json::Value::Array(list) => list.iter().any(|s| reaches_secret(s, schemas, seen)),
            serde_json::Value::Object(_) => reaches_secret(&schema[*key], schemas, seen),
            _ => false,
        })
}

/// An authenticated `POST` (one that takes an `Idempotency-Key`) whose success answer carries a secret is in
/// `ANSWER_NOT_STORED`, and every entry there is such a route: the frame would otherwise keep the secret in
/// `idempotency_keys.answer` for 24 hours. A `Public` `POST` (no `Idempotency-Key`) whose success answer carries a
/// secret is in `PUBLIC_SECRET_ANSWERS`, and every entry there is such a route (the 4f409a7 review's finding 1):
/// the frame never keys a `Public` entry, and that list names what depends on it. A `RouteEntry::secret_request` is in
/// neither: the frame never keys it, so it stores no answer.
#[test]
fn an_answer_with_a_secret_is_never_stored() -> Result<(), String> {
    // Every entry, also one `serve` does not mount yet: the lists must hold before a route is served.
    let table = krishiv_platform_api::RouteTable::new(platformd::entries())
        .map_err(|p| format!("{p:?}"))?;
    let doc = document(&table, Surface::Public).map_err(|p| format!("{p:?}"))?;
    let schemas = &doc["components"]["schemas"];
    let mut found = std::collections::BTreeSet::new();
    let mut found_public = std::collections::BTreeSet::new();
    let never_keyed: Vec<_> = platformd::entries()
        .into_iter()
        .filter(|e| e.secret_request)
        .filter_map(|e| e.doc.as_ref().map(|d| d.operation_id))
        .collect();
    for item in doc["paths"].as_object().ok_or("no paths")?.values() {
        let Some(op) = item.get("post") else { continue };
        let keyed = op["parameters"]
            .as_array()
            .is_some_and(|ps| ps.iter().any(|p| p["name"] == "Idempotency-Key"));
        let secret = op["responses"].as_object().is_some_and(|answers| {
            answers.iter().any(|(status, answer)| {
                status.starts_with('2')
                    && answer
                        .pointer("/content/application~1json/schema")
                        .is_some_and(|s| reaches_secret(s, schemas, &mut Default::default()))
            })
        });
        if secret {
            let id = op["operationId"]
                .as_str()
                .ok_or("no operationId")?
                .to_owned();
            if keyed {
                found.insert(id);
            } else if !never_keyed.contains(&id.as_str()) {
                found_public.insert(id);
            }
        }
    }
    let listed: std::collections::BTreeSet<String> = krishiv_platform_identity::ANSWER_NOT_STORED
        .iter()
        .map(|s| (*s).to_owned())
        .collect();
    let listed_public: std::collections::BTreeSet<String> =
        krishiv_platform_identity::PUBLIC_SECRET_ANSWERS
            .iter()
            .map(|s| (*s).to_owned())
            .collect();
    let unlisted: Vec<_> = found.difference(&listed).collect();
    let stray: Vec<_> = listed.difference(&found).collect();
    let unlisted_public: Vec<_> = found_public.difference(&listed_public).collect();
    let stray_public: Vec<_> = listed_public.difference(&found_public).collect();
    if unlisted.is_empty()
        && stray.is_empty()
        && unlisted_public.is_empty()
        && stray_public.is_empty()
    {
        Ok(())
    } else {
        Err(format!(
            "answers with a secret not in ANSWER_NOT_STORED: {unlisted:?}; listed but answering no secret: \
             {stray:?}; Public answers with a secret not in PUBLIC_SECRET_ANSWERS: {unlisted_public:?}; listed \
             but not a Public POST answering a secret: {stray_public:?}"
        ))
    }
}

/// An authenticated `POST` whose request body reaches `format: password` is a `RouteEntry::secret_request`, which has no
/// `Idempotency-Key`, and every such entry is one of these routes: the frame would otherwise keep a plain SHA-256 of the
/// password in `idempotency_keys.request_hash` for 24 hours.
#[test]
fn a_request_with_a_secret_is_never_hashed() -> Result<(), String> {
    // Every entry, also one `serve` does not mount yet: the lists must hold before a route is served.
    let table = krishiv_platform_api::RouteTable::new(platformd::entries())
        .map_err(|p| format!("{p:?}"))?;
    let doc = document(&table, Surface::Public).map_err(|p| format!("{p:?}"))?;
    let schemas = &doc["components"]["schemas"];
    let (mut found, mut unmarked) = (std::collections::BTreeSet::new(), Vec::new());
    for item in doc["paths"].as_object().ok_or("no paths")?.values() {
        let Some(op) = item.get("post") else { continue };
        let keyed = op["parameters"]
            .as_array()
            .is_some_and(|ps| ps.iter().any(|p| p["name"] == "Idempotency-Key"));
        let secret = op
            .pointer("/requestBody/content/application~1json/schema")
            .is_some_and(|s| reaches_secret(s, schemas, &mut Default::default()));
        let id = op["operationId"].as_str().ok_or("no operationId")?;
        if keyed && secret {
            unmarked.push(id.to_owned());
        }
        if secret {
            found.insert(id.to_owned());
        }
    }
    let stray: Vec<_> = platformd::entries()
        .into_iter()
        .filter(|e| e.secret_request)
        .map(|e| e.doc.as_ref().map_or(e.path, |d| d.operation_id))
        .filter(|id| !found.contains(*id))
        .collect();
    if unmarked.is_empty() && stray.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "requests with a secret that are no `secret_request`: {unmarked:?}; marked but carrying no secret: \
             {stray:?}"
        ))
    }
}

/// Which side of an operation a schema is on.
#[derive(Clone, Copy, PartialEq)]
enum Side {
    /// What `responses` reach: an open field is `anyOf` its known values and any string.
    Answer,
    /// What `parameters` and `requestBody` reach: an open field is the closed `enum` with the mark, since the server
    /// refuses a value its release does not know.
    Request,
}

/// One walk of a schema: the components already followed, the wrong shapes found and the enums met.
#[derive(Default)]
struct Walk {
    /// Components already followed (each once per walk).
    seen: std::collections::BTreeSet<String>,
    /// The wrong shapes, unknown `$ref`s and missing components found.
    wrong: Vec<String>,
    /// How many `enum`s the walk met, so a walk that no longer reaches the schemas fails.
    enums: usize,
}

/// Walks a schema through `$ref` (each component once per walk), never reading a `properties` map as a schema, and
/// reports an enum of the wrong shape for its side, a `$ref` outside `#/components/schemas/` and a `$ref` to a
/// missing component. `known_branch`: the schema is the first branch of an open `anyOf`, which holds the known
/// values.
fn enum_shapes(
    doc: &serde_json::Value,
    value: &serde_json::Value,
    side: Side,
    known_branch: bool,
    walk: &mut Walk,
) {
    use serde_json::Value;
    let mark = krishiv_platform_api::openapi::OPEN_MARK;
    match value {
        Value::Object(map) => {
            if let Some(reference) = map.get("$ref") {
                match reference
                    .as_str()
                    .and_then(|r| r.strip_prefix("#/components/schemas/"))
                {
                    None => walk
                        .wrong
                        .push(format!("a $ref this test does not follow: {reference}")),
                    Some(name) if doc["components"]["schemas"][name].is_null() => {
                        walk.wrong
                            .push(format!("a $ref to a missing component: {reference}"));
                    }
                    Some(name) => {
                        if walk.seen.insert(name.to_owned()) {
                            let target = &doc["components"]["schemas"][name];
                            enum_shapes(doc, target, side, false, walk);
                        }
                    }
                }
            }
            let open = map.get(mark) == Some(&Value::Bool(true));
            if map.contains_key("enum") {
                walk.enums += 1;
            }
            match side {
                Side::Answer if map.contains_key("enum") && !known_branch => {
                    walk.wrong
                        .push(format!("a closed enum in an answer: {value}"));
                }
                Side::Request if map.contains_key("anyOf") && open => {
                    walk.wrong
                        .push(format!("an open anyOf in a request: {value}"));
                }
                Side::Request if map.contains_key("enum") && !open => {
                    walk.wrong
                        .push(format!("an unmarked enum in a request: {value}"));
                }
                _ => {}
            }
            for (key, child) in map {
                match (key.as_str(), child) {
                    ("properties", Value::Object(fields)) => {
                        for field in fields.values() {
                            enum_shapes(doc, field, side, false, walk);
                        }
                    }
                    ("anyOf", Value::Array(branches)) if open => {
                        for (i, branch) in branches.iter().enumerate() {
                            enum_shapes(doc, branch, side, i == 0, walk);
                        }
                    }
                    _ => enum_shapes(doc, child, side, false, walk),
                }
            }
        }
        Value::Array(items) => {
            for item in items {
                enum_shapes(doc, item, side, false, walk);
            }
        }
        _ => {}
    }
}

/// Every open field has its side's shape in both documents, followed through `$ref` per operation: in what an answer
/// reaches it is `anyOf` its known values and any string; in what a request reaches it is the closed `enum` with the
/// mark (`docs/reference/api/compatibility.md`). A component both sides reach that holds an enum fails here, and its
/// author decides which shape it takes.
#[test]
fn open_fields_have_their_sides_shape() -> Result<(), String> {
    // Every entry, also one `serve` does not mount yet.
    let table = krishiv_platform_api::RouteTable::new(platformd::entries())
        .map_err(|p| format!("{p:?}"))?;
    let mut wrong = Vec::new();
    for surface in [Surface::Public, Surface::Internal] {
        let doc = document(&table, surface).map_err(|p| format!("{p:?}"))?;
        // Enums met per side: [answer, request].
        let mut enums = [0usize; 2];
        for (path, item) in doc["paths"].as_object().into_iter().flatten() {
            for (method, operation) in item.as_object().into_iter().flatten() {
                let name = format!("{method} {path}");
                // A path-level `parameters` (or any key that is not an operation) would be passed over below.
                if !operation["responses"].is_object() {
                    wrong.push(format!("{name}: not an operation with `responses`"));
                    continue;
                }
                for (side, parts) in [
                    (Side::Answer, &["responses"][..]),
                    (Side::Request, &["parameters", "requestBody"][..]),
                ] {
                    let mut walk = Walk::default();
                    for part in parts {
                        enum_shapes(&doc, &operation[*part], side, false, &mut walk);
                    }
                    enums[usize::from(side == Side::Request)] += walk.enums;
                    wrong.extend(walk.wrong.into_iter().map(|w| format!("{name}: {w}")));
                }
            }
        }
        if matches!(surface, Surface::Public) {
            assert!(
                enums.iter().all(|&n| n > 0),
                "enums met [answer, request]: {enums:?}"
            );
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    Ok(())
}

#[test]
fn a_workspace_name_schema_leaves_out_the_reserved_names() -> Result<(), String> {
    // utoipa drops a bare `not`; the schema carries it as `x-krishiv-not` and the document renames it. Without it
    // the document allowed `default`, which the server refuses (live scan ST202).
    let table = platformd::route_table().map_err(|p| format!("{p:?}"))?;
    let text = document_text(&table, Surface::Public).map_err(|p| format!("{p:?}"))?;
    if text.contains(krishiv_platform_api::openapi::NOT_MARK) {
        return Err(format!(
            "{} left in the document",
            krishiv_platform_api::openapi::NOT_MARK
        ));
    }
    let doc: serde_json::Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
    let not = &doc["components"]["schemas"]["WorkspaceNamed"]["properties"]["name"]["not"]["anyOf"];
    let patterns: Vec<&str> = not
        .as_array()
        .ok_or("WorkspaceNamed.name has no `not`")?
        .iter()
        .filter_map(|p| p["pattern"].as_str())
        .collect();
    for name in krishiv_platform_identity::tenancy::RESERVED_WORKSPACE_NAMES {
        let any_case: String = name
            .chars()
            .map(|c| format!("[{}{}]", c.to_ascii_lowercase(), c.to_ascii_uppercase()))
            .collect();
        if !patterns.contains(&format!("^{any_case}$").as_str()) {
            return Err(format!("the schema allows the reserved name {name}"));
        }
    }
    Ok(())
}

/// A module joins two lists, the served one and the documented one: none may be in the first only.
#[test]
fn every_served_route_is_documented() {
    let documented: Vec<String> = platformd::entries()
        .iter()
        .map(|e| format!("{e:?}"))
        .collect();
    let missing: Vec<String> = platformd::serve::public_entries()
        .iter()
        .map(|e| format!("{e:?}"))
        .filter(|e| !documented.contains(e))
        .collect();
    assert!(missing.is_empty(), "{missing:#?}");
}
