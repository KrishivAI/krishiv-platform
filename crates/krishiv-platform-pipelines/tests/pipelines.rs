// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The pipelines API over a real store: records, files, versions, rights, storage folders and the audit trail.

mod common;

use std::sync::Arc;

use axum::http::StatusCode;
use common::{ALL, Fallible, Setup, Workspace, app, app_with, get, send, send_with};
use krishiv_platform_api::idempotency::Idempotency;
use krishiv_platform_pipelines::NOT_FOUND;
use krishiv_platform_pipelines::pipelines::{
    MANAGED_BY_PROJECT, MAX_PIPELINES, NAME_TAKEN, STORAGE_CLAIMED,
};
use krishiv_platform_pipelines::project::{DEFINITION_INVALID, LIMIT_EXCEEDED, PROJECT_FILE};
use krishiv_platform_testkit::TestDb;
use krishiv_platform_types::PageToken;
use krishiv_platform_types::clock::SystemClock;
use serde_json::{Value, json};

const TABLES: [&str; 4] = [
    "pipelines",
    "pipeline_versions",
    "pipeline_files",
    "pipeline_storage_claims",
];

/// A project with one SQL file, kept at `storage`.
fn project(name: &str, storage: Option<&str>, sql: &str) -> Value {
    let storage = storage.map_or_else(String::new, |uri| format!("storage: {uri}\n"));
    json!([
        {
            "path": PROJECT_FILE,
            "content": format!(
                "name: {name}\n{storage}libraries:\n  - glob:\n      include: transformations/**\n"
            ),
        },
        { "path": "transformations/orders.sql", "content": sql },
    ])
}

fn new(name: &str, storage: Option<&str>) -> Value {
    json!({ "name": name, "files": project(name, storage, "SELECT 1") })
}

#[tokio::test]
async fn a_new_pipeline_has_a_starter_file_and_a_folder_of_its_own() -> Fallible {
    let db = TestDb::new().await?;
    let place = Workspace::make(&db, "w").await?;
    let owner = app_with(&db, place.person(), &[])?;
    let made = send(
        &owner,
        "POST",
        &place.path(""),
        Some(&json!({ "name": "Orders" })),
    )
    .await?;
    assert_eq!(made.status, StatusCode::CREATED, "{}", made.body);
    let id = made.text("id")?;
    assert!(id.starts_with("pl_"), "{id}");
    assert_eq!(made.etag.as_deref(), Some("\"1\""));
    assert!(
        made.location.as_deref().is_some_and(|at| at.ends_with(&id)),
        "{made:?}"
    );
    assert_eq!(made.body["current_version"], 1);
    assert_eq!(made.body["owner"]["id"], made.body["run_as"]["id"]);
    let storage = made.text("storage")?;
    assert!(
        storage.starts_with("s3://managed/o/") && storage.contains("/_pipelines/"),
        "{storage}"
    );

    let version = get(&owner, &place.path(&format!("/{id}/versions/1"))).await?;
    assert_eq!(version.status, StatusCode::OK, "{}", version.body);
    assert_eq!(version.body["state"], "saved");
    assert!(version.text("id")?.starts_with("plv_"));
    assert_eq!(version.body["files"][0]["path"], PROJECT_FILE);
    let file = version.body["files"][0]["content"]
        .as_str()
        .unwrap_or_default();
    assert!(file.contains(&storage), "{file}");

    // By id and by name, whatever the case of the name.
    for by in [id.as_str(), "Orders", "orders"] {
        let read = get(&owner, &place.path(&format!("/{by}"))).await?;
        assert_eq!(read.status, StatusCode::OK, "{by}: {}", read.body);
        assert_eq!(read.body, made.body);
    }
    Ok(())
}

#[tokio::test]
async fn a_name_is_taken_once_in_a_workspace_whatever_its_case() -> Fallible {
    let db = TestDb::new().await?;
    let place = Workspace::make(&db, "w").await?;
    let owner = app_with(&db, place.person(), &[])?;
    let made = send(&owner, "POST", &place.path(""), Some(&json!({"name": "a"}))).await?;
    assert_eq!(made.status, StatusCode::CREATED, "{}", made.body);
    let again = send(&owner, "POST", &place.path(""), Some(&json!({"name": "A"}))).await?;
    assert_eq!(again.status, StatusCode::CONFLICT, "{}", again.body);
    assert_eq!(again.class(), NAME_TAKEN);

    let beside = Workspace::beside(&db, place.org, "w2").await?;
    let there = send(
        &owner,
        "POST",
        &beside.path(""),
        Some(&json!({"name": "a"})),
    )
    .await?;
    assert_eq!(there.status, StatusCode::CREATED, "{}", there.body);
    Ok(())
}

#[tokio::test]
async fn a_change_of_files_makes_a_version_and_no_change_makes_none() -> Fallible {
    let db = TestDb::new().await?;
    let place = Workspace::make(&db, "w").await?;
    let owner = app_with(&db, place.person(), &[])?;
    let made = send(
        &owner,
        "POST",
        &place.path(""),
        Some(&new("p", Some("s3://team/p"))),
    )
    .await?;
    assert_eq!(made.status, StatusCode::CREATED, "{}", made.body);
    let at = place.path(&format!("/{}", made.text("id")?));

    let same = json!({ "name": "p", "files": project("p", Some("s3://team/p"), "SELECT 1") });
    let same = send_with(&owner, "PATCH", &at, Some(&same), &[("if-match", "\"1\"")]).await?;
    assert_eq!(same.status, StatusCode::OK, "{}", same.body);
    assert_eq!(
        (&same.body["version"], &same.body["current_version"]),
        (&json!(1), &json!(1))
    );

    let next = json!({ "files": project("p", Some("s3://team/p"), "SELECT 2") });
    let changed = send_with(&owner, "PATCH", &at, Some(&next), &[("if-match", "\"1\"")]).await?;
    assert_eq!(changed.status, StatusCode::OK, "{}", changed.body);
    assert_eq!(
        (&changed.body["version"], &changed.body["current_version"]),
        (&json!(2), &json!(2))
    );
    assert_eq!(changed.etag.as_deref(), Some("\"2\""));

    let stale = send_with(&owner, "PATCH", &at, Some(&next), &[("if-match", "\"1\"")]).await?;
    assert_eq!(
        stale.status,
        StatusCode::PRECONDITION_FAILED,
        "{}",
        stale.body
    );

    // The first version stays as it was, and the file both share is kept once.
    let first = get(&owner, &format!("{at}/versions/1")).await?;
    assert_eq!(first.body["files"][1]["content"], "SELECT 1");
    let list = get(&owner, &format!("{at}/versions")).await?;
    let numbers: Vec<_> = list.body["items"]
        .as_array()
        .ok_or("no versions")?
        .iter()
        .map(|version| version["number"].clone())
        .collect();
    assert_eq!(numbers, [json!(2), json!(1)]);
    let kept = place
        .texts(&db, "SELECT count(*)::text FROM pipeline_files")
        .await?;
    assert_eq!(kept, ["3"]);

    let trail = place
        .texts(
            &db,
            "SELECT concat_ws(' ', action, outcome) FROM audit_records \
             WHERE object_kind = 'pipeline' ORDER BY at, insert_order",
        )
        .await?;
    assert_eq!(
        trail
            .iter()
            .filter(|line| line.ends_with("allowed"))
            .count(),
        2,
        "{trail:?}"
    );
    Ok(())
}

#[tokio::test]
async fn rights_decide_who_reads_changes_and_deletes() -> Fallible {
    let db = TestDb::new().await?;
    let place = Workspace::make(&db, "w").await?;
    let owner = app_with(&db, place.person(), &[])?;
    let made = send(&owner, "POST", &place.path(""), Some(&json!({"name": "p"}))).await?;
    assert_eq!(made.status, StatusCode::CREATED, "{}", made.body);
    let at = place.path(&format!("/{}", made.text("id")?));
    let change = json!({ "description": "new" });

    let stranger = app_with(&db, place.person(), &[])?;
    for (method, uri, body) in [
        ("GET", at.clone(), None),
        ("GET", format!("{at}/versions"), None),
        ("GET", format!("{at}/versions/1"), None),
        ("PATCH", at.clone(), Some(&change)),
        ("DELETE", at.clone(), None),
        ("POST", format!("{at}:undelete"), None),
    ] {
        let answer = send(&stranger, method, &uri, body).await?;
        assert_eq!(answer.status, StatusCode::NOT_FOUND, "{method} {uri}");
        assert_eq!(answer.class(), NOT_FOUND, "{method} {uri}");
    }
    let list = get(&stranger, &place.path("")).await?;
    assert_eq!(list.body["items"], json!([]));

    let reader = app_with(&db, place.person(), &["read"])?;
    assert_eq!(get(&reader, &at).await?.status, StatusCode::OK);
    let refused = send(&reader, "PATCH", &at, Some(&change)).await?;
    assert_eq!(refused.status, StatusCode::FORBIDDEN, "{}", refused.body);

    let writer = app_with(&db, place.person(), &["read", "write"])?;
    let changed = send(&writer, "PATCH", &at, Some(&change)).await?;
    assert_eq!(changed.status, StatusCode::OK, "{}", changed.body);
    let refused = send(&writer, "DELETE", &at, None).await?;
    assert_eq!(refused.status, StatusCode::FORBIDDEN, "{}", refused.body);

    let manager = app_with(&db, place.person(), ALL)?;
    let gone = send(&manager, "DELETE", &at, None).await?;
    assert_eq!(gone.status, StatusCode::NO_CONTENT, "{}", gone.body);

    // The refusals are in the trail with the changes.
    let refusals = place
        .texts(
            &db,
            "SELECT action FROM audit_records WHERE outcome = 'denied' ORDER BY at, insert_order",
        )
        .await?;
    assert!(
        refusals.iter().any(|action| action == "pipeline.update")
            && refusals.iter().any(|action| action == "pipeline.delete"),
        "{refusals:?}"
    );
    Ok(())
}

#[tokio::test]
async fn a_deleted_pipeline_keeps_its_folder_and_comes_back_whole() -> Fallible {
    let db = TestDb::new().await?;
    let place = Workspace::make(&db, "w").await?;
    let owner = app_with(&db, place.person(), &[])?;
    let made = send(
        &owner,
        "POST",
        &place.path(""),
        Some(&new("p", Some("s3://team/p"))),
    )
    .await?;
    assert_eq!(made.status, StatusCode::CREATED, "{}", made.body);
    let id = made.text("id")?;
    let at = place.path(&format!("/{id}"));
    let gone = send(&owner, "DELETE", &at, None).await?;
    assert_eq!(gone.status, StatusCode::NO_CONTENT, "{}", gone.body);
    assert_eq!(get(&owner, &at).await?.status, StatusCode::NOT_FOUND);
    assert_eq!(get(&owner, &place.path("")).await?.body["items"], json!([]));
    let deleted = get(&owner, &place.path("?deleted=true")).await?;
    assert_eq!(deleted.body["items"][0]["id"], json!(id));
    assert!(deleted.body["items"][0]["deleted_at"].is_string());
    let found = get(&owner, &place.path("?deleted=true&q=P")).await?;
    assert_eq!(found.body["items"][0]["id"], json!(id), "in any case");
    for none in ["%25", "_", "px"] {
        let found = get(&owner, &place.path(&format!("?deleted=true&q={none}"))).await?;
        assert_eq!(found.body["items"], json!([]), "{none}");
    }
    for bad in ["", "%20", "a%00b"] {
        let refused = get(&owner, &place.path(&format!("?q={bad}"))).await?;
        assert_eq!(refused.status, StatusCode::BAD_REQUEST, "{bad:?}");
    }

    // The folder still holds its state, so nobody else gets it.
    let other = send(
        &owner,
        "POST",
        &place.path(""),
        Some(&new("q", Some("s3://team/p"))),
    )
    .await?;
    assert_eq!(other.status, StatusCode::CONFLICT, "{}", other.body);
    assert_eq!(other.class(), STORAGE_CLAIMED);
    assert!(
        other.message().contains("deleted pipeline `p`"),
        "{}",
        other.message()
    );

    // The name is free meanwhile: while another has it, the pipeline does not come back.
    let same_name = send(&owner, "POST", &place.path(""), Some(&json!({"name": "p"}))).await?;
    assert_eq!(same_name.status, StatusCode::CREATED, "{}", same_name.body);
    let blocked = send(&owner, "POST", &format!("{at}:undelete"), None).await?;
    assert_eq!(blocked.status, StatusCode::CONFLICT, "{}", blocked.body);
    assert_eq!(blocked.class(), NAME_TAKEN);
    let renamed = send(
        &owner,
        "PATCH",
        &place.path(&format!("/{}", same_name.text("id")?)),
        Some(&json!({"name": "r"})),
    )
    .await?;
    assert_eq!(renamed.status, StatusCode::OK, "{}", renamed.body);

    let back = send(&owner, "POST", &format!("{at}:undelete"), None).await?;
    assert_eq!(back.status, StatusCode::OK, "{}", back.body);
    assert_eq!(back.body["id"], json!(id));
    assert_eq!(back.body["storage"], "s3://team/p");
    assert_eq!(back.body["current_version"], 1);
    assert!(back.body.get("deleted_at").is_none());
    assert_eq!(get(&owner, &at).await?.status, StatusCode::OK);
    Ok(())
}

#[tokio::test]
async fn one_folder_belongs_to_one_pipeline_of_the_organization() -> Fallible {
    let db = TestDb::new().await?;
    let place = Workspace::make(&db, "w").await?;
    let beside = Workspace::beside(&db, place.org, "w2").await?;
    let owner = app_with(&db, place.person(), &[])?;
    let made = send(
        &owner,
        "POST",
        &place.path(""),
        Some(&new("p", Some("s3://team/a/b"))),
    )
    .await?;
    assert_eq!(made.status, StatusCode::CREATED, "{}", made.body);

    // The same folder, one inside it, one around it, and the same one under another scheme.
    for (n, folder) in [
        "s3://team/a/b",
        "s3://team/a/b/c",
        "s3://team/a",
        "s3a://team/a/b",
    ]
    .into_iter()
    .enumerate()
    {
        for at in [&place, &beside] {
            let name = format!("q{n}");
            let answer = send(
                &owner,
                "POST",
                &at.path(""),
                Some(&new(&name, Some(folder))),
            )
            .await?;
            assert_eq!(
                answer.status,
                StatusCode::CONFLICT,
                "{folder}: {}",
                answer.body
            );
            assert_eq!(answer.class(), STORAGE_CLAIMED, "{folder}");
        }
    }
    // A name that only starts the same is another folder.
    let next = send(
        &owner,
        "POST",
        &beside.path(""),
        Some(&new("bc", Some("s3://team/a/bc"))),
    )
    .await?;
    assert_eq!(next.status, StatusCode::CREATED, "{}", next.body);

    // Who may not read the other pipeline does not learn its name.
    let stranger = app_with(&db, place.person(), &[])?;
    let hidden = send(
        &stranger,
        "POST",
        &place.path(""),
        Some(&new("z", Some("s3://team/a/b"))),
    )
    .await?;
    assert_eq!(hidden.class(), STORAGE_CLAIMED);
    assert!(!hidden.message().contains("`p`"), "{}", hidden.message());
    Ok(())
}

#[tokio::test]
async fn two_creates_at_once_never_share_a_folder() -> Fallible {
    let db = TestDb::new().await?;
    let place = Workspace::make(&db, "w").await?;
    let beside = Workspace::beside(&db, place.org, "w2").await?;
    let owner = app_with(&db, place.person(), &[])?;
    let (outer, inner) = (
        new("outer", Some("s3://team/x")),
        new("inner", Some("s3://team/x/y")),
    );
    let (first, second) = (place.path(""), beside.path(""));
    let (a, b) = tokio::join!(
        send(&owner, "POST", &first, Some(&outer)),
        send(&owner, "POST", &second, Some(&inner)),
    );
    let mut statuses = [a?.status, b?.status];
    statuses.sort();
    assert_eq!(statuses, [StatusCode::CREATED, StatusCode::CONFLICT]);
    Ok(())
}

#[tokio::test]
async fn of_two_changes_at_once_with_one_etag_one_is_kept() -> Fallible {
    let db = TestDb::new().await?;
    let place = Workspace::make(&db, "w").await?;
    let owner = app_with(&db, place.person(), &[])?;
    let made = send(
        &owner,
        "POST",
        &place.path(""),
        Some(&new("p", Some("s3://team/p"))),
    )
    .await?;
    assert_eq!(made.status, StatusCode::CREATED, "{}", made.body);
    let at = place.path(&format!("/{}", made.text("id")?));
    let one = json!({"files": project("p", Some("s3://team/p"), "SELECT 2")});
    let two = json!({"files": project("p", Some("s3://team/p"), "SELECT 3")});
    let first = [("if-match", "\"1\"")];
    let (a, b) = tokio::join!(
        send_with(&owner, "PATCH", &at, Some(&one), &first),
        send_with(&owner, "PATCH", &at, Some(&two), &first),
    );
    let mut statuses = [a?.status, b?.status];
    statuses.sort();
    assert_eq!(statuses, [StatusCode::OK, StatusCode::PRECONDITION_FAILED]);
    let numbers = place
        .texts(
            &db,
            "SELECT number::text FROM pipeline_versions ORDER BY number",
        )
        .await?;
    assert_eq!(numbers, ["1", "2"]);
    assert_eq!(get(&owner, &at).await?.body["current_version"], 2);
    Ok(())
}

#[tokio::test]
async fn of_a_change_and_a_delete_at_once_one_is_kept() -> Fallible {
    let db = TestDb::new().await?;
    let place = Workspace::make(&db, "w").await?;
    let owner = app_with(&db, place.person(), &[])?;
    let made = send(&owner, "POST", &place.path(""), Some(&json!({"name": "p"}))).await?;
    assert_eq!(made.status, StatusCode::CREATED, "{}", made.body);
    let at = place.path(&format!("/{}", made.text("id")?));
    let renamed = json!({"name": "q"});
    let first = [("if-match", "\"1\"")];
    let (changed, deleted) = tokio::join!(
        send_with(&owner, "PATCH", &at, Some(&renamed), &first),
        send_with(&owner, "DELETE", &at, None, &first),
    );
    let statuses = (changed?.status, deleted?.status);
    let rows = place
        .texts(
            &db,
            "SELECT name || ' ' || (deleted_at IS NOT NULL)::text || ' ' || version::text FROM pipelines",
        )
        .await?;
    if statuses.0 == StatusCode::OK {
        assert_eq!(statuses.1, StatusCode::PRECONDITION_FAILED);
        assert_eq!(rows, ["q false 2"]);
    } else {
        assert_eq!(statuses, (StatusCode::NOT_FOUND, StatusCode::NO_CONTENT));
        assert_eq!(rows, ["p true 2"]);
    }
    Ok(())
}

#[tokio::test]
async fn a_pipeline_of_a_deployed_project_changes_only_there() -> Fallible {
    let db = TestDb::new().await?;
    let place = Workspace::make(&db, "w").await?;
    let owner = app_with(&db, place.person(), &[])?;
    let made = send(&owner, "POST", &place.path(""), Some(&json!({"name": "p"}))).await?;
    assert_eq!(made.status, StatusCode::CREATED, "{}", made.body);
    let at = place.path(&format!("/{}", made.text("id")?));
    let mut tx = db.store.workspace(place.org, place.ws).await?;
    sqlx::query("UPDATE pipelines SET managed_by = 'project'")
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    let changed = send(&owner, "PATCH", &at, Some(&json!({"name": "q"}))).await?;
    let deleted = send(&owner, "DELETE", &at, None).await?;

    let mut tx = db.store.workspace(place.org, place.ws).await?;
    sqlx::query("UPDATE pipelines SET deleted_at = now(), deleted_by = owner_principal")
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    let restored = send(&owner, "POST", &format!("{at}:undelete"), None).await?;
    for refused in [changed, deleted, restored] {
        assert_eq!(refused.status, StatusCode::CONFLICT, "{}", refused.body);
        assert_eq!(refused.class(), MANAGED_BY_PROJECT);
    }
    let rows = place
        .texts(
            &db,
            "SELECT name || ' ' || (deleted_at IS NOT NULL)::text || ' ' || version::text FROM pipelines",
        )
        .await?;
    assert_eq!(rows, ["p true 1"]);
    Ok(())
}

#[tokio::test]
async fn a_folder_of_ones_own_needs_an_external_location() -> Fallible {
    let db = TestDb::new().await?;
    let place = Workspace::make(&db, "w").await?;
    let owner = app_with(&db, place.person(), &[])?;
    let refused = send(
        &owner,
        "POST",
        &place.path(""),
        Some(&new("p", Some("s3://elsewhere/p"))),
    )
    .await?;
    assert_eq!(refused.status, StatusCode::FORBIDDEN, "{}", refused.body);

    let bare = app(
        &db,
        place.person(),
        Setup {
            managed: false,
            ..Setup::default()
        },
    )?;
    let none = send(&bare, "POST", &place.path(""), Some(&json!({"name": "p"}))).await?;
    assert_eq!(none.status, StatusCode::BAD_REQUEST, "{}", none.body);
    assert_eq!(none.class(), DEFINITION_INVALID);
    Ok(())
}

#[tokio::test]
async fn a_wrong_project_is_refused_and_leaves_nothing() -> Fallible {
    let db = TestDb::new().await?;
    let place = Workspace::make(&db, "w").await?;
    let owner = app_with(&db, place.person(), &[])?;
    for files in [
        json!([{ "path": "a.sql", "content": "SELECT 1" }]),
        json!([{ "path": PROJECT_FILE, "content": "name: [" }]),
        json!([{ "path": PROJECT_FILE, "content": "name: p\nnonsense: 1\n" }]),
        json!([{ "path": "../a.sql", "content": "SELECT 1" }]),
        json!([
            { "path": "a.sql", "content": "SELECT 1" },
            { "path": "a.sql", "content": "SELECT 2" },
        ]),
    ] {
        let body = json!({ "name": "p", "files": files });
        let answer = send(&owner, "POST", &place.path(""), Some(&body)).await?;
        assert_eq!(
            answer.status,
            StatusCode::BAD_REQUEST,
            "{body}: {}",
            answer.body
        );
    }
    for table in [
        "SELECT count(*)::text FROM pipelines",
        "SELECT count(*)::text FROM pipeline_files",
        "SELECT count(*)::text FROM pipeline_storage_claims",
    ] {
        assert_eq!(place.texts(&db, table).await?, ["0"], "{table}");
    }
    Ok(())
}

#[tokio::test]
async fn a_workspace_keeps_files_up_to_its_limit() -> Fallible {
    let db = TestDb::new().await?;
    let place = Workspace::make(&db, "w").await?;
    let owner = app(
        &db,
        place.person(),
        Setup {
            most_stored: Some(1_000),
            ..Setup::default()
        },
    )?;
    let made = send(&owner, "POST", &place.path(""), Some(&json!({"name": "p"}))).await?;
    assert_eq!(made.status, StatusCode::CREATED, "{}", made.body);
    let storage = made.text("storage")?;
    let at = place.path(&format!("/{}", made.text("id")?));
    let large = json!({ "files": project("p", Some(&storage), &"x".repeat(1_000)) });
    let refused = send(&owner, "PATCH", &at, Some(&large)).await?;
    assert_eq!(refused.status, StatusCode::FORBIDDEN, "{}", refused.body);
    assert_eq!(refused.class(), LIMIT_EXCEEDED);
    let after = get(&owner, &at).await?;
    assert_eq!(after.body["current_version"], 1);
    Ok(())
}

#[tokio::test]
async fn a_workspace_holds_a_limited_number_of_pipelines() -> Fallible {
    let db = TestDb::new().await?;
    let place = Workspace::make(&db, "w").await?;
    let owner = app_with(&db, place.person(), &[])?;
    let made = send(&owner, "POST", &place.path(""), Some(&json!({"name": "p"}))).await?;
    assert_eq!(made.status, StatusCode::CREATED, "{}", made.body);
    let mut tx = db.store.workspace(place.org, place.ws).await?;
    sqlx::query(
        "WITH n AS (SELECT i, gen_random_uuid() AS id, gen_random_uuid() AS version \
                    FROM generate_series(2, $1) AS i), \
              made AS (INSERT INTO pipelines (org_id, workspace_id, id, name, name_key, description, owner_principal, \
                                              storage_uri, current_version_id, created_by) \
                       SELECT p.org_id, p.workspace_id, n.id, 'p' || n.i, 'p' || n.i, '', p.owner_principal, \
                              p.storage_uri || n.i, n.version, p.created_by FROM n, pipelines p) \
         INSERT INTO pipeline_versions (org_id, workspace_id, id, pipeline_id, number, files, source, created_by) \
         SELECT v.org_id, v.workspace_id, n.version, n.id, 1, v.files, v.source, v.created_by FROM n, pipeline_versions v",
    )
    .bind(MAX_PIPELINES)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    let over = send(
        &owner,
        "POST",
        &place.path(""),
        Some(&json!({"name": "more"})),
    )
    .await?;
    assert_eq!(over.status, StatusCode::FORBIDDEN, "{}", over.body);
    assert_eq!(over.class(), LIMIT_EXCEEDED);
    Ok(())
}

#[tokio::test]
async fn the_list_goes_page_by_page_and_leaves_none_out() -> Fallible {
    let db = TestDb::new().await?;
    let place = Workspace::make(&db, "w").await?;
    let owner = app_with(&db, place.person(), &[])?;
    let other = app_with(&db, place.person(), &[])?;
    for name in ["a", "b", "c"] {
        let made = send(
            &owner,
            "POST",
            &place.path(""),
            Some(&json!({ "name": name })),
        )
        .await?;
        assert_eq!(made.status, StatusCode::CREATED, "{}", made.body);
    }
    let hidden = send(&other, "POST", &place.path(""), Some(&json!({"name": "d"}))).await?;
    assert_eq!(hidden.status, StatusCode::CREATED, "{}", hidden.body);

    let mut seen = Vec::new();
    let mut uri = place.path("?page_size=2");
    for _ in 0..4 {
        let page = get(&owner, &uri).await?;
        assert_eq!(page.status, StatusCode::OK, "{}", page.body);
        for pipeline in page.body["items"].as_array().ok_or("no list")? {
            seen.push(pipeline["name"].as_str().unwrap_or_default().to_owned());
        }
        let Some(token) = page.body["next_page_token"].as_str() else {
            break;
        };
        uri = place.path(&format!("?page_size=2&page_token={token}"));
    }
    seen.sort();
    assert_eq!(seen, ["a", "b", "c"]);

    let reader = app_with(&db, place.person(), &["read"])?;
    let all = get(&reader, &place.path("")).await?;
    assert_eq!(all.body["items"].as_array().map(Vec::len), Some(4));
    Ok(())
}

#[tokio::test]
async fn a_repeated_create_with_one_key_makes_one_pipeline() -> Fallible {
    let db = TestDb::new().await?;
    let place = Workspace::make(&db, "w").await?;
    let owner = app(
        &db,
        place.person(),
        Setup {
            keys: Some(Idempotency::new(db.store.clone(), Arc::new(SystemClock))),
            ..Setup::default()
        },
    )?;
    let body = json!({ "name": "p" });
    let key = [("idempotency-key", "one")];
    let first = send_with(&owner, "POST", &place.path(""), Some(&body), &key).await?;
    assert_eq!(first.status, StatusCode::CREATED, "{}", first.body);
    let again = send_with(&owner, "POST", &place.path(""), Some(&body), &key).await?;
    assert_eq!(again.status, StatusCode::CREATED, "{}", again.body);
    assert_eq!(again.body, first.body);
    assert_eq!(again.etag, first.etag);
    let made = place
        .texts(&db, "SELECT count(*)::text FROM pipelines")
        .await?;
    assert_eq!(made, ["1"]);
    Ok(())
}

#[tokio::test]
async fn no_table_shows_another_organizations_rows() -> Fallible {
    let db = TestDb::new().await?;
    let place = Workspace::make(&db, "w").await?;
    let foreign = Workspace::make(&db, "v").await?;
    let owner = app_with(&db, place.person(), &[])?;
    let made = send(
        &owner,
        "POST",
        &place.path(""),
        Some(&new("p", Some("s3://team/p"))),
    )
    .await?;
    assert_eq!(made.status, StatusCode::CREATED, "{}", made.body);
    for table in TABLES {
        let count = |place: Workspace| {
            let store = db.store.clone();
            async move {
                let mut tx = store.workspace(place.org, place.ws).await?;
                let query = format!("SELECT count(*) FROM {table}");
                let count: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(query))
                    .fetch_one(&mut *tx)
                    .await?;
                tx.rollback().await?;
                Fallible::Ok(count)
            }
        };
        assert!(count(place).await? > 0, "{table}");
        assert_eq!(count(foreign).await?, 0, "{table}");
    }
    // Another organization reads nothing of it, and may keep a pipeline at the same address.
    let theirs = app_with(&db, foreign.person(), ALL)?;
    let read = get(&theirs, &foreign.path(&format!("/{}", made.text("id")?))).await?;
    assert_eq!(read.status, StatusCode::NOT_FOUND, "{}", read.body);
    let same = send(
        &theirs,
        "POST",
        &foreign.path(""),
        Some(&new("p", Some("s3://team/p"))),
    )
    .await?;
    assert_eq!(same.status, StatusCode::CREATED, "{}", same.body);
    Ok(())
}

/// `read_one` and `read_page`, which the MCP read tools call.
#[tokio::test]
async fn a_read_sees_only_what_the_caller_may() -> Fallible {
    let db = TestDb::new().await?;
    let place = Workspace::make(&db, "w").await?;
    let owner = place.person();
    let other = place.person();
    let path = place.path("");
    for name in ["one", "two"] {
        let made = send(
            &app(&db, owner, Setup::default())?,
            "POST",
            &path,
            Some(&json!({"name": name})),
        )
        .await?;
        assert_eq!(made.status, 201, "{:?}", made.body);
    }

    let plain = common::pipelines(
        &db,
        &Setup {
            holds: &[],
            ..Setup::default()
        },
    );
    let reader = common::pipelines(
        &db,
        &Setup {
            holds: ALL,
            ..Setup::default()
        },
    );

    // The owner lists their own with no grant, another person lists none.
    assert_eq!(
        plain
            .read_page(&owner, place.ws, None, None)
            .await?
            .items
            .len(),
        2
    );
    assert!(
        plain
            .read_page(&other, place.ws, None, None)
            .await?
            .items
            .is_empty()
    );
    assert_eq!(
        reader
            .read_page(&other, place.ws, None, None)
            .await?
            .items
            .len(),
        2
    );

    // Forbidden and missing answer alike.
    for name in ["one", "missing"] {
        let refused = plain
            .read_one(&other, place.ws, name)
            .await
            .err()
            .ok_or(name)?;
        assert_eq!(
            (refused.status(), refused.class()),
            (404, Some(NOT_FOUND)),
            "{name}"
        );
    }
    assert_eq!(reader.read_one(&other, place.ws, "one").await?.name, "one");

    // Two pages, no token on the last one.
    let first = reader.read_page(&other, place.ws, Some(1), None).await?;
    assert_eq!(first.items.len(), 1);
    assert!(first.next_page_token.is_some());
    let second = reader
        .read_page(&other, place.ws, Some(1), first.next_page_token)
        .await?;
    assert_eq!(second.items.len(), 1);
    assert!(second.next_page_token.is_none());

    for (size, token) in [(Some(0), None), (Some(1001), None), (None, Some("!"))] {
        let token = token.map(PageToken::new);
        let refused = reader.read_page(&other, place.ws, size, token).await.err();
        assert_eq!(refused.map(|e| e.status()), Some(400), "{size:?}");
    }
    Ok(())
}
