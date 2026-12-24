// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The reads: who sees which target, and what a target and its deployments answer.

use krishiv_platform_api::page;
use krishiv_platform_types::{JobId, PersonId, ProjectDeploymentId, ServicePrincipalId};
use serde_json::json;

use super::*;

const NOBODY: Access = Access {
    maker: None,
    admin: None,
};

async fn get(w: &World, who: Uuid, access: Access, path: &str) -> TestResult<(StatusCode, Value)> {
    let ws = WorkspaceId::from_uuid(w.ws);
    let request = Request::get(format!("/api/v1/w/{ws}/projects{path}")).body(Body::empty())?;
    let response = app_as(w, who, access, ROOMY)?.oneshot(request).await?;
    let status = response.status();
    let body = to_bytes(response.into_body(), 1 << 20).await?;
    Ok((status, serde_json::from_slice(&body)?))
}

fn usr(id: Uuid) -> String {
    PersonId::from_uuid(id).to_string()
}

fn dep(id: Uuid) -> String {
    ProjectDeploymentId::from_uuid(id).to_string()
}

/// The per-person target `dev` beside `prod` of `sales`, with a row for each of `people`.
async fn per_person(w: &World, people: &[Uuid]) -> TestResult<Vec<Uuid>> {
    let name = Uuid::new_v4();
    w.exec(
        "INSERT INTO project_target_names (org_id, workspace_id, id, project_id, name, per_person, created_by) \
         SELECT org_id, workspace_id, $3, id, 'dev', true, $4 FROM projects \
         WHERE org_id = $1 AND workspace_id = $2",
        &[name, w.ann],
        &[],
    )
    .await?;
    let mut rows = Vec::new();
    for person in people {
        let row = Uuid::new_v4();
        w.exec(
            "INSERT INTO project_targets (org_id, workspace_id, id, target_name_id, per_person, person_id, owner_id) \
             VALUES ($1, $2, $3, $4, true, $5, $5)",
            &[row, name, *person],
            &[],
        )
        .await?;
        rows.push(row);
    }
    Ok(rows)
}

/// Two ended deployments of `target` by Bob, the second current: `(old, now)`.
pub(super) async fn two_deployments(w: &World, target: Uuid) -> TestResult<(Uuid, Uuid)> {
    let [old, now] = [(); 2].map(|()| Uuid::new_v4());
    w.exec(
        "INSERT INTO project_deployments (org_id, workspace_id, id, target_id, deployed_by, bundle_hash, \
                                          resolved_hash, outcome, ended_at, created_at, storage, \
                                          previous_deployment_id, rollback_to_id, run_as) \
         VALUES ($1, $2, $3, $5, $6, $8, $8, 'done', now(), '2026-12-01T10:00:00.000001Z', 'lost', NULL, NULL, NULL), \
                ($1, $2, $4, $5, $6, $9, $9, 'partial', now(), '2026-12-01T10:00:00.000002Z', 'held', $3, $3, $7)",
        &[old, now, target, w.bob, w.ann],
        &[b"old", b"now"],
    )
    .await?;
    w.exec(
        "UPDATE project_targets SET current_deployment_id = $3 \
         WHERE org_id = $1 AND workspace_id = $2 AND id = $4",
        &[now, target],
        &[],
    )
    .await?;
    Ok((old, now))
}

fn names(body: &Value) -> Vec<String> {
    let item = |i: &Value| {
        Some(format!(
            "{}/{}",
            i["project"].as_str()?,
            i["target"].as_str()?
        ))
    };
    body["items"]
        .as_array()
        .map(|items| items.iter().filter_map(item).collect())
        .unwrap_or_default()
}

#[tokio::test]
async fn the_list_holds_what_the_caller_may_use() -> TestResult {
    let w = world().await?;
    w.target().await?;
    per_person(&w, &[w.bob]).await?;
    let carl = principal(&w, "person", "Carl", Some("carl@example.com")).await?;

    // Bob: his own row, and nothing of Ann's. Carl has no row, so he is not told of the name.
    let (status, body) = get(&w, w.bob, NOBODY, "").await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(names(&body), ["sales/dev"]);
    assert_eq!(body["items"][0]["owner"]["id"], usr(w.bob));
    assert_eq!(body["items"][0]["people"], Value::Null);
    assert!(names(&get(&w, carl, NOBODY, "").await?.1).is_empty());
    // Who may make projects sees the per-person name without a row, and no other's shared target.
    let maker = Access {
        maker: Some(carl),
        admin: None,
    };
    let (_, body) = get(&w, carl, maker, "").await?;
    assert_eq!(names(&body), ["sales/dev"]);
    assert_eq!(body["items"][0]["owner"], Value::Null);

    // An admin sees all, and who is not active.
    let mut tx = w.db.store.organization(w.org).await?;
    sqlx::query("UPDATE principals SET state = 'deactivated' WHERE org_id = $1 AND id <> $2")
        .bind(w.org)
        .bind(carl)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    let admin = Access {
        maker: None,
        admin: Some(carl),
    };
    let (_, body) = get(&w, carl, admin, "").await?;
    assert_eq!(names(&body), ["sales/dev", "sales/prod"]);
    let [dev, prod] = [0, 1].map(|i| &body["items"][i]);
    assert_eq!(
        (&dev["people"], &dev["inactive_people"]),
        (&1.into(), &1.into())
    );
    assert_eq!(prod["owner"]["active"], false);
    assert_eq!(prod["people"], Value::Null);

    // One at a time gives the same, and a token is good for its own list only.
    let (_, first) = get(&w, carl, admin, "?page_size=1").await?;
    assert_eq!(names(&first), ["sales/dev"]);
    let token = first["next_page_token"].as_str().ok_or("no token")?;
    let (_, second) = get(&w, carl, admin, &format!("?page_size=1&page_token={token}")).await?;
    assert_eq!(names(&second), ["sales/prod"]);
    assert_eq!(second["next_page_token"], Value::Null);
    let path = format!("/sales/targets/prod/deployments?page_token={token}");
    assert_eq!(
        get(&w, carl, admin, &path).await?.0,
        StatusCode::BAD_REQUEST
    );
    Ok(())
}

#[tokio::test]
async fn another_persons_target_looks_like_none() -> TestResult {
    let w = world().await?;
    let prod = w.target().await?;
    let (_, now) = two_deployments(&w, prod).await?;
    let rows = per_person(&w, &[w.ann, w.bob]).await?;
    let (_, anns) = two_deployments(&w, rows[0]).await?;
    let (ann, now, anns) = (usr(w.ann), dep(now), dep(anns));
    let maker = Access {
        maker: Some(w.bob),
        admin: None,
    };
    for access in [NOBODY, maker] {
        for path in [
            "/sales/targets/prod".to_owned(),
            "/sales/targets/prod/deployments".to_owned(),
            format!("/sales/targets/prod/deployments/{now}"),
            format!("/sales/targets/prod?person={ann}"),
            format!("/sales/targets/dev?person={ann}"),
            format!("/sales/targets/dev/deployments?person={ann}"),
            format!("/sales/targets/dev/deployments/{anns}?person={ann}"),
            // Ann's deployment through Bob's own row.
            format!("/sales/targets/dev/deployments/{anns}"),
            "/sales/targets/nothing".to_owned(),
            "/nothing/targets/prod".to_owned(),
            "/a%00b/targets/prod".to_owned(),
            "/sales/targets/p%00".to_owned(),
        ] {
            let (status, body) = get(&w, w.bob, access, &path).await?;
            assert_eq!(status, StatusCode::NOT_FOUND, "{path}: {body}");
        }
    }
    let (_, own) = get(&w, w.bob, NOBODY, "/sales/targets/dev").await?;
    assert_eq!(own["owner"]["id"], usr(w.bob));
    assert_eq!(
        (&own["current"], &own["people"]),
        (&Value::Null, &Value::Null)
    );

    // An admin names the person; for someone without a row it is not there.
    let carl = principal(&w, "person", "Carl", Some("carl@example.com")).await?;
    let admin = Access {
        maker: None,
        admin: Some(carl),
    };
    let (_, body) = get(&w, carl, admin, &format!("/sales/targets/dev?person={ann}")).await?;
    assert_eq!(body["owner"]["id"], ann);
    assert_eq!(body["current"]["id"], anns);
    let people: Vec<&str> = body["people"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|p| p["person"]["name"].as_str())
        .collect();
    assert_eq!(people, ["Ann", "Bob"]);
    assert_eq!(body["people"][0]["current_deployment"], anns);
    // Carl has no row yet: the name is there, its history is empty.
    let (status, body) = get(&w, carl, admin, "/sales/targets/dev/deployments").await?;
    assert_eq!(
        (status, body["items"].clone()),
        (StatusCode::OK, Value::Array(Vec::new()))
    );
    let gone = format!("/sales/targets/dev?person={}", usr(Uuid::new_v4()));
    assert_eq!(get(&w, carl, admin, &gone).await?.0, StatusCode::NOT_FOUND);
    for bad in [
        "/sales/targets/dev?person=Ann".to_owned(),
        format!("/sales/targets/prod?person={ann}"),
    ] {
        let (status, _) = get(&w, carl, admin, &bad).await?;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}");
    }
    Ok(())
}

#[tokio::test]
async fn deployments_come_newest_first_with_what_each_became() -> TestResult {
    let w = world().await?;
    let target = w.target().await?;
    let (old, now) = two_deployments(&w, target).await?;
    let list = "/sales/targets/prod/deployments";

    let (status, body) = get(&w, w.ann, NOBODY, list).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    let [newest, oldest] = [0, 1].map(|i| body["items"][i].clone());
    assert_eq!(newest["id"], dep(now));
    assert_eq!(newest["version"], version(b"now"));
    assert_eq!(newest["previous"], version(b"old"));
    assert_eq!(
        (&newest["state"], &newest["outcome"]),
        (&"partial".into(), &"partial".into())
    );
    assert_eq!(
        (&newest["by"], &newest["by_id"]),
        (&"Bob".into(), &usr(w.bob).into())
    );
    assert_eq!(newest["run_as"]["name"], "Ann");
    assert_eq!(newest["rollback_to"], dep(old));
    assert_eq!(newest["stored"], true);
    assert_eq!(oldest["id"], dep(old));
    assert_eq!(
        (&oldest["state"], &oldest["outcome"]),
        (&"superseded".into(), &"done".into())
    );
    assert_eq!(
        (&oldest["previous"], &oldest["run_as"]),
        (&Value::Null, &Value::Null)
    );
    assert_eq!(oldest["stored"], false);
    assert_eq!(oldest["created_at"], "2026-12-01T10:00:00.000001Z");

    // Two that are a microsecond apart come on two pages.
    let (_, first) = get(&w, w.ann, NOBODY, &format!("{list}?page_size=1")).await?;
    let token = first["next_page_token"].as_str().ok_or("no token")?;
    let next = format!("{list}?page_size=1&page_token={token}");
    let (_, second) = get(&w, w.ann, NOBODY, &next).await?;
    assert_eq!(second["items"], Value::Array(vec![oldest]));
    assert_eq!(second["next_page_token"], Value::Null);

    let (_, body) = get(&w, w.ann, NOBODY, "/sales/targets/prod").await?;
    assert_eq!(body["current"], newest);
    Ok(())
}

#[tokio::test]
async fn one_deployment_has_its_resources_in_their_order() -> TestResult {
    let w = world().await?;
    let target = w.target().await?;
    let (old, now) = two_deployments(&w, target).await?;
    let [schema, job] = [(); 2].map(|()| Uuid::new_v4());
    w.exec(
        "INSERT INTO project_deployment_resources (org_id, workspace_id, deployment_id, address, turn, action, \
                                                   object_id, seen_version, drift, state, error_class, error_message) \
         VALUES ($1, $2, $3, 'job/daily', 1, 'update', $5, '1', '[]', 'failed', 'KRISHIV_X', 'It moved.'), \
                ($1, $2, $3, 'schema/raw', 0, 'create', $4, '', '[]', 'done', NULL, NULL), \
                ($1, $2, $3, 'job/old', 2, 'delete', NULL, '1', '[]', 'not_run', NULL, NULL)",
        &[now, schema, job],
        &[],
    )
    .await?;
    let path = |id: &str| format!("/sales/targets/prod/deployments/{id}");
    let (status, body) = get(&w, w.ann, NOBODY, &path(&dep(now))).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["id"], dep(now));
    let resource = |address: &str,
                    action: &str,
                    object: Option<String>,
                    state: &str,
                    failed: bool| {
        serde_json::json!({
            "address": address, "action": action, "object_id": object, "state": state,
            "error": failed.then_some("It moved."), "error_class": failed.then_some("KRISHIV_X"),
        })
    };
    let job = JobId::from_uuid(job).to_string();
    assert_eq!(
        body["resources"],
        Value::Array(vec![
            resource(
                "schema/raw",
                "create",
                Some(schema.to_string()),
                "done",
                false
            ),
            resource("job/daily", "update", Some(job), "failed", true),
            resource("job/old", "delete", None, "not_run", false),
        ])
    );
    let (_, body) = get(&w, w.ann, NOBODY, &path(&dep(old))).await?;
    assert_eq!(body["resources"], Value::Array(Vec::new()));
    for none in [dep(Uuid::new_v4()), "d1".to_owned()] {
        let (status, _) = get(&w, w.ann, NOBODY, &path(&none)).await?;
        assert_eq!(status, StatusCode::NOT_FOUND, "{none}");
    }
    Ok(())
}

type Recorded = (
    String,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    Value,
);

async fn records(w: &World) -> TestResult<Vec<Recorded>> {
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    let rows = sqlx::query_as(
        "SELECT action, principal_id, principal_kind, object_kind, object_id, details FROM audit_records \
         WHERE outcome = 'allowed' ORDER BY at, id",
    )
    .fetch_all(&mut *tx)
    .await?;
    tx.rollback().await?;
    Ok(rows)
}

#[tokio::test]
async fn a_download_is_the_tar_and_leaves_one_record() -> TestResult {
    let w = world().await?;
    let target = w.target().await?;
    let (old, now) = two_deployments(&w, target).await?;
    // The files of the old one are stored again. It stays without them.
    for tar in [b"old", b"now"] {
        drop(w.upload(w.bob, tar, ROOMY).await?);
    }
    let path = |id: &str| format!("/sales/targets/prod/deployments/{id}/bundle");

    let (status, body) = get(&w, w.ann, NOBODY, &path(&dep(old))).await?;
    assert_eq!(status, StatusCode::GONE, "{body}");
    assert_eq!(body["error"]["code"], "not_found");
    assert_eq!(
        body["error"]["class"],
        "KRISHIV_PROJECT_DEPLOYMENT_FILES_REMOVED"
    );
    // Bob deployed it, but the target is Ann's.
    for (who, id) in [
        (w.bob, dep(now)),
        (w.ann, dep(target)),
        (w.ann, "d1".into()),
    ] {
        let (status, _) = get(&w, who, NOBODY, &path(&id)).await?;
        assert_eq!(status, StatusCode::NOT_FOUND, "{id}");
    }
    assert!(records(&w).await?.is_empty());

    let ws = WorkspaceId::from_uuid(w.ws);
    let uri = format!("/api/v1/w/{ws}/projects{}", path(&dep(now)));
    let response = app_as(&w, w.ann, NOBODY, ROOMY)?
        .oneshot(Request::get(uri).body(Body::empty())?)
        .await?;
    assert_eq!(response.status(), StatusCode::OK);
    let header = |name: &str| response.headers().get(name).and_then(|v| v.to_str().ok());
    assert_eq!(header("content-type"), Some("application/x-tar"));
    assert_eq!(header("x-content-type-options"), Some("nosniff"));
    let name = format!("attachment; filename=\"{}.tar\"", dep(now));
    assert_eq!(header("content-disposition"), Some(name.as_str()));
    assert_eq!(&to_bytes(response.into_body(), 1 << 20).await?[..], b"now");
    let details =
        serde_json::json!({"project": "sales", "target": "prod", "version": version(b"now")});
    assert_eq!(
        records(&w).await?,
        [(
            "project_deployment.download".to_owned(),
            Some(usr(w.ann)),
            Some("person".to_owned()),
            Some("project_deployment".to_owned()),
            Some(dep(now)),
            details,
        )]
    );
    Ok(())
}

#[tokio::test]
async fn a_page_token_with_changed_keys_is_refused() -> TestResult {
    let w = world().await?;
    let target = w.target().await?;
    let (_, now) = two_deployments(&w, target).await?;
    let token = |keys: Vec<Value>| {
        page::encode(keys, &page::filters_of(None), jiff::Timestamp::now())
            .as_str()
            .to_owned()
    };
    let deployments = "/sales/targets/prod/deployments";
    for (path, keys) in [
        ("", vec![json!("a\0"), json!("b")]),
        ("", vec![json!("a"), json!("b\0")]),
        (deployments, vec![json!(i64::MAX), json!(dep(now))]),
        (deployments, vec![json!(i64::MIN), json!(dep(now))]),
        // A time long before any that the database can hold.
        (
            deployments,
            vec![json!(-300_000_000_000_000_000_i64), json!(dep(now))],
        ),
    ] {
        let path = format!("{path}?page_token={}", token(keys.clone()));
        let (status, body) = get(&w, w.ann, NOBODY, &path).await?;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{keys:?}: {body}");
    }
    let path = format!("?page_token={}", token(vec![json!("a"), json!("b")]));
    let (status, body) = get(&w, w.ann, NOBODY, &path).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    Ok(())
}

#[tokio::test]
async fn a_download_by_a_service_or_an_agent_says_so_and_whose_row_it_was() -> TestResult {
    let w = world().await?;
    w.target().await?;
    let rows = per_person(&w, &[w.bob]).await?;
    let (_, now) = two_deployments(&w, rows[0]).await?;
    drop(w.upload(w.bob, b"now", ROOMY).await?);
    let ws = WorkspaceId::from_uuid(w.ws);
    let path = format!("dev/deployments/{}/bundle?person={}", dep(now), usr(w.bob));
    let mut expected = Vec::new();
    for (kind, name) in [("service", "Nightly"), ("agent", "Robot")] {
        let who = principal(&w, kind, name, None).await?;
        let admin = Access {
            maker: None,
            admin: Some(who),
        };
        let request = Request::get(format!("/api/v1/w/{ws}/projects/sales/targets/{path}"));
        let response = app_as(&w, who, admin, ROOMY)?
            .oneshot(request.body(Body::empty())?)
            .await?;
        assert_eq!(response.status(), StatusCode::OK, "{kind}");
        let id = ServicePrincipalId::from_uuid(who).to_string();
        expected.push((Some(id), Some(kind.to_owned()), json!(usr(w.bob))));
    }
    let recorded: Vec<_> = records(&w)
        .await?
        .into_iter()
        .map(|r| (r.1, r.2, r.5["person"].clone()))
        .collect();
    assert_eq!(recorded, expected);
    Ok(())
}
