// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
use serde_json::json;

use super::*;

fn key() -> Value {
    json!({"name": "Idempotency-Key", "in": "header"})
}

fn names(served: &Value, draft: &Value) -> Result<Vec<String>, String> {
    Ok(keyed(served, draft)?.into_iter().collect())
}

#[test]
fn a_mark_on_the_operation_its_path_or_behind_a_reference_counts() -> Result<(), String> {
    let served = json!({
        "components": {"parameters": {"Key": key()}},
        "paths": {
            "/a": {"post": {"parameters": [key()]}, "get": {}},
            "/b": {"parameters": [key()], "post": {}},
            "/c": {"post": {"parameters": [{"$ref": "#/components/parameters/Key"}]}},
            "/d": {"post": {"parameters": [{"name": "Idempotency-Key", "in": "query"}]}},
        },
    });
    assert_eq!(
        names(&served, &json!({"paths": {}}))?,
        ["POST /a", "POST /b", "POST /c"]
    );
    Ok(())
}

#[test]
fn the_draft_decides_only_for_what_is_not_served() -> Result<(), String> {
    let served = json!({"paths": {"/a": {"post": {}}, "/b": {"post": {"parameters": [key()]}}}});
    let draft = json!({"paths": {
        "/a": {"post": {"parameters": [key()]}},
        "/b": {"post": {}},
        "/c": {"post": {"parameters": [key()]}},
    }});
    assert_eq!(names(&served, &draft)?, ["POST /b", "POST /c"]);
    Ok(())
}

#[test]
fn a_body_with_a_secret_in_either_document_is_never_keyed() -> Result<(), String> {
    let body =
        json!({"content": {"application/json": {"schema": {"$ref": "#/components/schemas/A"}}}});
    let secret = json!({
        // A reference back to itself ends the walk instead of repeating it.
        "components": {"schemas": {"A": {"properties": {
            "again": {"$ref": "#/components/schemas/A"},
            "word": {"type": "string", "format": "password"},
        }}}},
        "paths": {"/a": {"post": {"parameters": [key()], "requestBody": body}}},
    });
    let plain = json!({"paths": {"/a": {"post": {"parameters": [key()]}}}});
    let none = json!({"paths": {}});
    assert!(names(&secret, &none)?.is_empty());
    assert!(names(&none, &secret)?.is_empty());
    assert!(names(&plain, &secret)?.is_empty());
    assert_eq!(names(&plain, &none)?, ["POST /a"]);
    Ok(())
}

#[test]
fn a_reference_to_nothing_or_to_itself_is_an_error() {
    let none = json!({"paths": {}});
    let missing = json!({"paths": {"/a": {"post": {"requestBody": {"$ref": "#/components/x"}}}}});
    assert!(names(&missing, &none).is_err_and(|e| e.contains("POST /a")));
    let looped = json!({
        "components": {"parameters": {"K": {"$ref": "#/components/parameters/K"}}},
        "paths": {"/a": {"post": {"parameters": [{"$ref": "#/components/parameters/K"}]}}},
    });
    assert!(names(&looped, &none).is_err_and(|e| e.contains("itself")));
}

#[test]
fn the_module_lists_each_path_once_under_its_method() -> Result<(), String> {
    let operations = ["POST /api/v1/a", "DELETE /api/v1/b/{id}", "POST /api/v1/c"];
    let text = typescript(&operations.map(str::to_owned).into())?;
    assert!(text.contains("  DELETE: `\nb/{id}\n`,\n  POST: `\na\nc\n`,\n};"));
    Ok(())
}

#[test]
fn an_operation_outside_the_api_is_an_error() {
    let outside = ["POST /healthz".to_owned()].into();
    assert!(typescript(&outside).is_err_and(|e| e.contains("/healthz")));
}
