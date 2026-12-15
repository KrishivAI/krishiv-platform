// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! The breaking-change check's fixtures: one per refused kind of breaking change,
//! the sunset cases (one week out, moved earlier, a removal marked in one released document only), and the
//! changes that pass.

use serde_json::{Value, json};

use super::{Exceptions, Released, check, plus_one_year, today};

const TODAY: &str = "2028-06-01";

/// A document with one answer schema `Job` and one request schema `JobSpec`, both through `/jobs`.
fn base() -> Value {
    json!({
        "openapi": "3.1.0",
        "info": {"title": "t", "version": "v1"},
        "paths": {
            "/api/v1/w/{ws}/jobs": {
                "get": {
                    "operationId": "list_jobs",
                    "parameters": [
                        {"name": "ws", "in": "path", "required": true, "schema": {"type": "string"}},
                        {"name": "state", "in": "query", "required": false, "schema": {"type": "string"}}
                    ],
                    "responses": {
                        "200": {"description": "d", "content": {"application/json": {"schema": {"$ref": "#/components/schemas/Job"}}}},
                        "default": {"description": "e"}
                    }
                },
                "post": {
                    "operationId": "create_job",
                    "requestBody": {"required": true, "content": {"application/json": {"schema": {"$ref": "#/components/schemas/JobSpec"}}}},
                    "responses": {"201": {"description": "d", "content": {"application/json": {"schema": {"$ref": "#/components/schemas/Job"}}}}}
                }
            },
            "/api/v1/version": {"get": {"operationId": "get_version", "responses": {"200": {"description": "d"}}}}
        },
        "components": {"schemas": {
            "Job": {
                "type": "object",
                "required": ["id", "state"],
                "properties": {
                    "id": {"type": "string"},
                    "state": {"type": "string", "enum": ["pending", "running"], "x-krishiv-open": true},
                    "note": {"type": "string"}
                }
            },
            "JobSpec": {
                "type": "object",
                "required": ["name"],
                "properties": {
                    "name": {"type": "string", "maxLength": 100},
                    "size": {"type": "integer", "default": 1},
                    "tags": {"type": "array", "items": {"type": "string"}}
                }
            }
        }}
    })
}

fn released(version: (u64, u64, u64), at: &str, doc: Value) -> Released {
    let mut doc = doc;
    doc["info"]["x-krishiv-released-at"] = Value::from(at);
    Released {
        version,
        released_at: Some(at.to_owned()),
        doc,
    }
}

fn run(history: &[Released], current: &Value) -> Vec<String> {
    check(history, current, TODAY, &Exceptions::default())
}

fn one(history: &[Released], current: &Value, expected: &str) {
    let findings = run(history, current);
    assert!(
        findings.len() == 1 && findings[0].contains(expected),
        "expected one finding with {expected:?}, got {findings:?}"
    );
}

fn after(edit: impl FnOnce(&mut Value)) -> Value {
    let mut doc = base();
    edit(&mut doc);
    doc
}

fn last() -> Vec<Released> {
    vec![released((0, 1, 0), "2027-01-10", base())]
}

#[test]
fn nothing_released_or_nothing_changed_passes() {
    assert!(run(&[], &json!({})).is_empty());
    assert!(run(&last(), &base()).is_empty());
}

#[test]
fn additions_pass() {
    let current = after(|d| {
        d["paths"]["/api/v1/w/{ws}/runs"] = json!({"get": {"operationId": "list_runs", "responses": {"200": {"description": "d"}}}});
        d["components"]["schemas"]["Job"]["properties"]["owner"] = json!({"type": "string"});
        d["components"]["schemas"]["Job"]["required"] = json!(["id", "state", "owner"]);
        d["components"]["schemas"]["JobSpec"]["properties"]["owner"] = json!({"type": "string"});
        d["components"]["schemas"]["Job"]["properties"]["state"]["enum"] =
            json!(["pending", "running", "failed"]);
        d["components"]["schemas"]["JobSpec"]["properties"]["name"]["maxLength"] = json!(200);
        d["paths"]["/api/v1/w/{ws}/jobs"]["get"]["responses"]["404"] = json!({"description": "d"});
    });
    assert!(
        run(&last(), &current).is_empty(),
        "{:?}",
        run(&last(), &current)
    );
}

#[test]
fn a_removed_operation_is_refused() {
    let current = after(|d| {
        d["paths"]["/api/v1/w/{ws}/jobs"]
            .as_object_mut()
            .map(|o| o.remove("post"));
    });
    one(
        &last(),
        &current,
        "POST /api/v1/w/{ws}/jobs: operation removed",
    );
}

#[test]
fn a_removed_field_is_refused() {
    let current = after(|d| {
        d["components"]["schemas"]["Job"]["properties"]
            .as_object_mut()
            .map(|o| o.remove("note"));
    });
    one(&last(), &current, "schema Job.note: field removed");
}

#[test]
fn a_removed_parameter_is_refused() {
    let current = after(|d| {
        d["paths"]["/api/v1/w/{ws}/jobs"]["get"]["parameters"]
            .as_array_mut()
            .map(Vec::pop);
    });
    one(
        &last(),
        &current,
        "parameter query state: parameter removed",
    );
}

#[test]
fn a_removed_value_is_refused() {
    let current = after(|d| {
        d["components"]["schemas"]["Job"]["properties"]["state"]["enum"] = json!(["pending"])
    });
    one(&last(), &current, "value \"running\" removed");
}

#[test]
fn a_removed_schema_is_refused() {
    let mut current = base();
    current["components"]["schemas"]
        .as_object_mut()
        .map(|o| o.remove("Job"));
    let findings = run(&last(), &current);
    assert!(
        findings.iter().any(|f| f == "schema Job: schema removed"),
        "{findings:?}"
    );
}

#[test]
fn a_new_required_request_field_is_refused() {
    let current = after(|d| {
        d["components"]["schemas"]["JobSpec"]["properties"]["owner"] = json!({"type": "string"});
        d["components"]["schemas"]["JobSpec"]["required"] = json!(["name", "owner"]);
    });
    one(
        &last(),
        &current,
        "schema JobSpec.owner: request field made required",
    );
}

#[test]
fn an_optional_request_field_made_required_is_refused() {
    let current =
        after(|d| d["components"]["schemas"]["JobSpec"]["required"] = json!(["name", "size"]));
    one(
        &last(),
        &current,
        "schema JobSpec.size: request field made required",
    );
}

#[test]
fn an_optional_parameter_made_required_and_a_new_required_one_are_refused() {
    let current = after(|d| {
        d["paths"]["/api/v1/w/{ws}/jobs"]["get"]["parameters"][1]["required"] = json!(true)
    });
    one(&last(), &current, "optional parameter made required");
    let current = after(|d| {
        if let Some(a) = d["paths"]["/api/v1/w/{ws}/jobs"]["get"]["parameters"].as_array_mut() {
            a.push(json!({"name": "kind", "in": "query", "required": true, "schema": {"type": "string"}}));
        }
    });
    one(
        &last(),
        &current,
        "parameter query kind: new required parameter",
    );
}

#[test]
fn an_answer_field_made_optional_is_refused() {
    let current = after(|d| d["components"]["schemas"]["Job"]["required"] = json!(["id"]));
    one(
        &last(),
        &current,
        "schema Job.state: answer field made optional",
    );
}

#[test]
fn a_changed_type_is_refused() {
    let current = after(|d| {
        d["components"]["schemas"]["JobSpec"]["properties"]["size"]["type"] = json!("string")
    });
    one(&last(), &current, "schema JobSpec.size: type changed");
    let current = after(|d| {
        d["paths"]["/api/v1/w/{ws}/jobs"]["get"]["responses"]["200"]["content"]["application/json"]
            ["schema"]["$ref"] = json!("#/components/schemas/JobSpec");
    });
    one(
        &last(),
        &current,
        "GET /api/v1/w/{ws}/jobs answer 200: type changed",
    );
}

#[test]
fn a_changed_default_is_refused() {
    let current = after(|d| {
        d["components"]["schemas"]["JobSpec"]["properties"]["size"]["default"] = json!(2)
    });
    one(&last(), &current, "schema JobSpec.size: default changed");
}

#[test]
fn a_removed_status_code_is_refused() {
    let current = after(|d| {
        d["paths"]["/api/v1/w/{ws}/jobs"]["post"]["responses"] =
            json!({"200": {"description": "d"}});
    });
    one(
        &last(),
        &current,
        "POST /api/v1/w/{ws}/jobs: answer 201 removed",
    );
}

#[test]
fn a_narrower_request_limit_is_refused() {
    let current = after(|d| {
        d["components"]["schemas"]["JobSpec"]["properties"]["name"]["maxLength"] = json!(50)
    });
    one(&last(), &current, "schema JobSpec.name: maxLength narrowed");
    let current = after(|d| {
        d["components"]["schemas"]["JobSpec"]["properties"]["tags"]["maxItems"] = json!(10)
    });
    one(&last(), &current, "schema JobSpec.tags: maxItems narrowed");
}

#[test]
fn a_new_required_request_body_is_refused() {
    let current = after(|d| {
        d["paths"]["/api/v1/version"]["get"]["requestBody"] = json!({"required": true, "content": {"application/json": {"schema": {"type": "object"}}}});
    });
    one(
        &last(),
        &current,
        "GET /api/v1/version: new required request body",
    );
}

/// Deprecates `POST /jobs` with `sunset` in `doc`, `x-krishiv-gone` too when `gone`.
fn deprecate(doc: &mut Value, sunset: &str, gone: bool) {
    let op = &mut doc["paths"]["/api/v1/w/{ws}/jobs"]["post"];
    op["deprecated"] = json!(true);
    op["x-krishiv-sunset"] = json!(sunset);
    if gone {
        op["x-krishiv-gone"] = json!(true);
        op["responses"] = json!({"410": {"description": "gone"}, "401": {"description": "d"}});
    }
}

#[test]
fn a_sunset_one_week_out_is_refused() {
    let current = after(|d| deprecate(d, "2028-06-08", false));
    one(
        &last(),
        &current,
        "sunset 2028-06-08 is less than 12 months after the deprecation (2028-06-01)",
    );
    let ok = after(|d| deprecate(d, "2029-06-01", false));
    assert!(run(&last(), &ok).is_empty(), "{:?}", run(&last(), &ok));
}

#[test]
fn a_sunset_is_counted_from_the_first_released_deprecation() {
    let old = after(|d| deprecate(d, "2028-03-01", false));
    let history = vec![released((0, 1, 0), "2027-01-10", old.clone())];
    let current = after(|d| deprecate(d, "2028-01-09", false));
    let findings = run(&history, &current);
    assert!(
        findings
            .iter()
            .any(|f| f.contains("sunset moved earlier (2028-03-01 to 2028-01-09)")),
        "{findings:?}"
    );
    assert!(
        findings
            .iter()
            .any(|f| f.contains("less than 12 months after the deprecation (2027-01-10)")),
        "{findings:?}"
    );
}

#[test]
fn a_sunset_moved_earlier_is_refused() {
    let history = vec![released(
        (0, 1, 0),
        "2027-01-10",
        after(|d| deprecate(d, "2029-01-01", false)),
    )];
    let current = after(|d| deprecate(d, "2028-12-01", false));
    one(
        &history,
        &current,
        "sunset moved earlier (2029-01-01 to 2028-12-01)",
    );
}

#[test]
fn x_krishiv_gone_passes_after_the_sunset_and_not_before() {
    let history = vec![
        released(
            (0, 1, 0),
            "2027-01-10",
            after(|d| deprecate(d, "2028-02-01", false)),
        ),
        released(
            (0, 2, 0),
            "2027-04-10",
            after(|d| deprecate(d, "2028-02-01", false)),
        ),
    ];
    let gone = after(|d| deprecate(d, "2028-02-01", true));
    assert!(
        run(&history, &gone).is_empty(),
        "{:?}",
        run(&history, &gone)
    );
    let early = vec![released(
        (0, 1, 0),
        "2027-01-10",
        after(|d| deprecate(d, "2028-09-01", false)),
    )];
    let gone_early = after(|d| deprecate(d, "2028-09-01", true));
    let findings = run(&early, &gone_early);
    assert!(
        findings
            .iter()
            .any(|f| f.contains("x-krishiv-gone set before the sunset has passed")),
        "{findings:?}"
    );
}

#[test]
fn a_removal_after_its_sunset_passes() {
    let history = vec![
        released(
            (0, 1, 0),
            "2027-01-10",
            after(|d| deprecate(d, "2028-02-01", false)),
        ),
        released(
            (0, 2, 0),
            "2027-04-10",
            after(|d| deprecate(d, "2028-02-01", false)),
        ),
        released(
            (0, 3, 0),
            "2028-03-01",
            after(|d| deprecate(d, "2028-02-01", true)),
        ),
    ];
    let removed = after(|d| {
        d["paths"]["/api/v1/w/{ws}/jobs"]
            .as_object_mut()
            .map(|o| o.remove("post"));
    });
    assert!(
        run(&history, &removed).is_empty(),
        "{:?}",
        run(&history, &removed)
    );
    // The request type only that operation used leaves with it (review 3762bd8, finding 7).
    let with_its_schema = after(|d| {
        d["paths"]["/api/v1/w/{ws}/jobs"]
            .as_object_mut()
            .map(|o| o.remove("post"));
        d["components"]["schemas"]
            .as_object_mut()
            .map(|o| o.remove("JobSpec"));
    });
    assert!(
        run(&history, &with_its_schema).is_empty(),
        "{:?}",
        run(&history, &with_its_schema)
    );
    // While the operation stays, its schema may not leave.
    let schema_only = after(|d| {
        d["components"]["schemas"]
            .as_object_mut()
            .map(|o| o.remove("JobSpec"));
    });
    assert!(
        run(&history, &schema_only)
            .iter()
            .any(|f| f == "schema JobSpec: schema removed"),
        "{:?}",
        run(&history, &schema_only)
    );
    // Nor with a released operation that is not retired.
    let not_retired = after(|d| {
        d["paths"]["/api/v1/w/{ws}/jobs"]
            .as_object_mut()
            .map(|o| o.remove("post"));
        d["components"]["schemas"]
            .as_object_mut()
            .map(|o| o.remove("JobSpec"));
    });
    let findings = run(&last(), &not_retired);
    assert!(
        findings
            .iter()
            .any(|f| f == "schema JobSpec: schema removed"),
        "{findings:?}"
    );
}

#[test]
fn a_removal_marked_in_one_released_document_only_is_refused() {
    let history = vec![released(
        (0, 3, 0),
        "2028-03-01",
        after(|d| deprecate(d, "2028-02-01", true)),
    )];
    let removed = after(|d| {
        d["paths"]["/api/v1/w/{ws}/jobs"]
            .as_object_mut()
            .map(|o| o.remove("post"));
    });
    one(
        &history,
        &removed,
        "POST /api/v1/w/{ws}/jobs: operation removed",
    );
}

#[test]
fn a_removal_without_gone_or_before_the_sunset_is_refused() {
    let removed = after(|d| {
        d["paths"]["/api/v1/w/{ws}/jobs"]
            .as_object_mut()
            .map(|o| o.remove("post"));
    });
    let not_gone = vec![
        released(
            (0, 1, 0),
            "2027-01-10",
            after(|d| deprecate(d, "2028-02-01", false)),
        ),
        released(
            (0, 2, 0),
            "2027-04-10",
            after(|d| deprecate(d, "2028-02-01", false)),
        ),
    ];
    one(&not_gone, &removed, "operation removed");
    let not_past = vec![
        released(
            (0, 1, 0),
            "2027-01-10",
            after(|d| deprecate(d, "2028-09-01", true)),
        ),
        released(
            (0, 2, 0),
            "2027-04-10",
            after(|d| deprecate(d, "2028-09-01", true)),
        ),
    ];
    one(&not_past, &removed, "operation removed");
}

#[test]
fn a_deprecated_field_is_removed_after_its_sunset_in_two_minors() {
    let mark = |d: &mut Value| {
        let note = &mut d["components"]["schemas"]["Job"]["properties"]["note"];
        note["deprecated"] = json!(true);
        note["x-krishiv-sunset"] = json!("2028-02-01");
    };
    let history = vec![
        released((0, 1, 0), "2027-01-10", after(mark)),
        released((0, 2, 0), "2027-04-10", after(mark)),
    ];
    let removed = after(|d| {
        d["components"]["schemas"]["Job"]["properties"]
            .as_object_mut()
            .map(|o| o.remove("note"));
    });
    assert!(
        run(&history, &removed).is_empty(),
        "{:?}",
        run(&history, &removed)
    );
    one(&history[1..], &removed, "schema Job.note: field removed");
}

#[test]
fn a_preview_operation_is_outside_the_check() {
    let mut preview = base();
    preview["paths"]["/api/v1/w/{ws}/jobs"]["post"]["x-krishiv-stability"] = json!("preview");
    let history = vec![released((0, 1, 0), "2027-01-10", preview)];
    let mut removed = base();
    removed["paths"]["/api/v1/w/{ws}/jobs"]
        .as_object_mut()
        .map(|o| o.remove("post"));
    assert!(
        run(&history, &removed).is_empty(),
        "{:?}",
        run(&history, &removed)
    );
}

#[test]
fn an_exception_naming_an_adr_lets_one_finding_through() -> Result<(), String> {
    let dir = crate::files::scratch_dir("openapi-compat");
    let file = dir.join("openapi-exceptions.toml");
    std::fs::write(
        &file,
        "[[exception]]\nfinding = \"schema Job.note: field removed\"\nadr = 61\n",
    )
    .map_err(|e| e.to_string())?;
    let exceptions = Exceptions::load(&file).map_err(|e| e.join("; "))?;
    let current = after(|d| {
        d["components"]["schemas"]["Job"]["properties"]
            .as_object_mut()
            .map(|o| o.remove("note"));
        d["components"]["schemas"]["Job"]["properties"]
            .as_object_mut()
            .map(|o| o.remove("id"));
    });
    let findings = check(&last(), &current, TODAY, &exceptions);
    assert_eq!(findings, ["schema Job.id: field removed"]);
    std::fs::write(&file, "[[exception]]\nfinding = \"x\"\n").map_err(|e| e.to_string())?;
    assert!(Exceptions::load(&file).is_err());
    std::fs::remove_dir_all(&dir).map_err(|e| e.to_string())
}

#[test]
fn dates() {
    assert_eq!(plus_one_year("2027-01-10"), "2028-01-10");
    let t = today();
    assert_eq!(t.len(), 10);
    assert!(t.as_str() > "2026-01-01", "{t}");
}
