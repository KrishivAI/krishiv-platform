// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! J16 Governed access: governed tags and tag-based grants, time-bound grants; no masks or row filters in 0.2. Checkpoint: Sat 01-23.

use axum::http::{Method, StatusCode};
use serde_json::json;

use super::common::{Install, Step, pending};

#[test]
#[ignore = "ID-2"]
fn s01_a_tag_is_created() -> Step {
    pending(
        "ID-2",
        "a governed tag is created as a catalog object with an owner",
    )
}

#[test]
#[ignore = "ID-2"]
fn s02_a_tag_is_put_on_objects() -> Step {
    pending("ID-2", "a tag is put on a table and a column")
}

#[test]
#[ignore = "ID-2"]
fn s03_a_tag_grant_reaches_the_objects() -> Step {
    pending(
        "ID-2",
        "a grant on a tag gives access to every object that carries it",
    )
}

#[test]
#[ignore = "ID-2"]
fn s04_removing_the_tag_removes_access() -> Step {
    pending(
        "ID-2",
        "removing the tag from an object removes the access it gave",
    )
}

#[test]
#[ignore = "ID-1"]
fn s05_a_time_bound_grant_ends() -> Step {
    pending(
        "ID-1",
        "a time-bound grant works until its end and not after",
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "ID-2: tags; the plain-grant half runs"]
async fn s06_no_grant_is_not_found() -> Step {
    let install = Install::start().await?;
    let (outsider, token) = install.service_principal("outsider").await?;
    let queries = format!("/api/v1/w/{}/saved-queries", install.ws);
    install
        .call(&token, Method::GET, &queries, None, None)
        .await?
        .expect(StatusCode::NOT_FOUND)?;
    let workspace = format!("workspace/{}", install.ws);
    let explain = format!("/api/v1/w/{}/access:explain", install.ws);
    let grants = format!("/api/v1/w/{}/grants", install.ws);
    let asked = json!({ "principal": outsider, "verb": "USE", "object": workspace });
    let before = install
        .admin(Method::POST, &explain, Some(&asked))
        .await?
        .expect(StatusCode::OK)?;
    assert_eq!(before["allowed"], false, "{before}");
    let change = json!({ "object": workspace, "grantee": outsider, "verbs": ["USE"] });
    install
        .admin(Method::POST, &grants, Some(&change))
        .await?
        .expect(StatusCode::OK)?;
    let after = install
        .admin(Method::POST, &explain, Some(&asked))
        .await?
        .expect(StatusCode::OK)?;
    assert_eq!(after["allowed"], true, "{after}");
    install.stop().await
}

#[test]
#[ignore = "ID-2"]
fn s07_changes_are_audited() -> Step {
    pending(
        "ID-2",
        "the audit log has each tag and grant change with its actor",
    )
}

#[test]
#[ignore = "ID-2"]
fn s08_a_github_token_is_exchanged() -> Step {
    pending(
        "ID-2",
        "a token from GitHub is exchanged for a platform token with the mapped role",
    )
}

#[test]
#[ignore = "PG-2"]
fn s09_the_console_edits_tags_and_grants() -> Step {
    pending("PG-2", "the console edits tags and time-bound grants")
}

#[test]
#[ignore = "PG-2"]
fn s10_the_console_explains_access() -> Step {
    pending(
        "PG-2",
        "the console lists who can reach a table and through which grant",
    )
}
