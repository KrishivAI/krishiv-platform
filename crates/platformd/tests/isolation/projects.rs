// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Projects, their bundles and deployments.

use std::error::Error;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use krishiv_platform_testkit::TestDb;
use krishiv_platform_types::{PlatformId, ProjectDeploymentId, WorkspaceId};
use serde_json::Value;
use tower::ServiceExt;
use uuid::Uuid;

use super::{Class, Side, TestResult, classes, leaks, public_gets, world};

/// The public `GET`s of the area, classified.
pub(crate) const CLASSES: &[(&str, Class)] = &[
    ("/api/v1/w/{ws}/projects", Class::Projects),
    (
        "/api/v1/w/{ws}/projects/{project}/targets/{target}",
        Class::Projects,
    ),
    (
        "/api/v1/w/{ws}/projects/{project}/targets/{target}/drift",
        Class::Projects,
    ),
    (
        "/api/v1/w/{ws}/projects/{project}/targets/{target}/deployments",
        Class::Projects,
    ),
    (
        "/api/v1/w/{ws}/projects/{project}/targets/{target}/deployments/{deployment}",
        Class::Projects,
    ),
    (
        "/api/v1/w/{ws}/projects/{project}/targets/{target}/deployments/{deployment}/bundle",
        Class::Projects,
    ),
];

/// A project `name` of `s` with the shared target `prod` of the admin and one deployment of it that holds its files:
/// the deployment's id.
async fn a_deployed_project(
    db: &TestDb,
    s: &Side,
    name: &'static str,
) -> Result<String, Box<dyn Error>> {
    let [project, target_name, target, deployment] = [(); 4].map(|()| Uuid::new_v4());
    let mut tx = db.store.workspace(s.org, s.ws).await?;
    let rows: [(&str, &[Uuid]); 5] = [
        (
            "INSERT INTO projects (org_id, workspace_id, id, name, created_by) VALUES ($1, $2, $3, $5, $4)",
            &[project, s.admin],
        ),
        (
            "INSERT INTO project_target_names (org_id, workspace_id, id, project_id, name, per_person, created_by) \
             VALUES ($1, $2, $3, $4, 'prod', false, $5)",
            &[target_name, project, s.admin],
        ),
        (
            "INSERT INTO project_targets (org_id, workspace_id, id, target_name_id, per_person, owner_id) \
             VALUES ($1, $2, $3, $4, false, $5)",
            &[target, target_name, s.admin],
        ),
        (
            "INSERT INTO project_blobs (org_id, workspace_id, hash, bytes, size) \
             VALUES ($1, $2, decode(repeat('11', 32), 'hex'), 'tar'::bytea, 3)",
            &[],
        ),
        (
            "INSERT INTO project_deployments (org_id, workspace_id, id, target_id, deployed_by, bundle_hash, \
                                              resolved_hash, outcome, ended_at) \
             VALUES ($1, $2, $3, $4, $5, decode(repeat('11', 32), 'hex'), decode(repeat('11', 32), 'hex'), \
                     'done', now())",
            &[deployment, target, s.admin],
        ),
    ];
    for (at, (sql, binds)) in rows.into_iter().enumerate() {
        let mut query = sqlx::query(sql).bind(s.org).bind(s.ws);
        for bind in binds {
            query = query.bind(*bind);
        }
        if at == 0 {
            query = query.bind(name);
        }
        query.execute(&mut *tx).await?;
    }
    tx.commit().await?;
    Ok(ProjectDeploymentId::from_uuid(deployment).to_string())
}

/// Every project `GET`: with the caller's own workspace, project and deployment it answers `200` and shows nothing of
/// the other side; with the other organization's workspace, or its project or deployment in the caller's own
/// workspace, it answers as an absent one does.
#[tokio::test]
async fn the_other_organizations_projects_are_absent() -> TestResult {
    let w = world().await?;
    let a = (
        "alpha-sales",
        a_deployed_project(&w.db, &w.a, "alpha-sales").await?,
    );
    let b = (
        "beta-sales",
        a_deployed_project(&w.db, &w.b, "beta-sales").await?,
    );
    let absent_ws = WorkspaceId::from_uuid(Uuid::new_v4()).to_string();
    let absent_deployment = ProjectDeploymentId::from_uuid(Uuid::now_v7()).to_string();
    let mut tested = 0;
    for entry in public_gets() {
        if classes().find(|(p, _)| *p == entry.path).map(|(_, c)| *c) != Some(Class::Projects) {
            continue;
        }
        tested += 1;
        for ((me, other), (mine, theirs)) in w.pairs().into_iter().zip([(&a, &b), (&b, &a)]) {
            let at = |ws: &str, project: &str, deployment: &str| {
                entry
                    .path
                    .replace("{ws}", ws)
                    .replace("{project}", project)
                    .replace("{target}", "prod")
                    .replace("{deployment}", deployment)
            };
            let uri = at(&me.ws_id(), mine.0, &mine.1);
            // The bundle is a tar, so the body is read as text.
            let request = Request::get(uri.as_str())
                .header(header::AUTHORIZATION, format!("Bearer {}", me.token))
                .body(Body::empty())?;
            let response = w.app.clone().oneshot(request).await?;
            let status = response.status();
            let own = to_bytes(response.into_body(), 1 << 20).await?;
            let own = Value::String(String::from_utf8_lossy(&own).into_owned());
            assert_eq!(status, StatusCode::OK, "GET {uri}: {own}");
            assert!(leaks(&own, other).is_empty(), "GET {uri}: {own}");
            assert!(!own.to_string().contains(theirs.0), "GET {uri}: {own}");
            assert!(!own.to_string().contains(&theirs.1), "GET {uri}: {own}");
            let mut absent = vec![(
                at(&other.ws_id(), theirs.0, &theirs.1),
                at(&absent_ws, "nothing", &absent_deployment),
            )];
            if entry.path.contains("{project}") {
                absent.push((
                    at(&me.ws_id(), theirs.0, &theirs.1),
                    at(&me.ws_id(), "nothing", &absent_deployment),
                ));
            }
            if entry.path.contains("{deployment}") {
                absent.push((
                    at(&me.ws_id(), mine.0, &theirs.1),
                    at(&me.ws_id(), mine.0, &absent_deployment),
                ));
            }
            for (their_uri, none_uri) in absent {
                let (status, answer) = w.send(me, "GET", &their_uri, None).await?;
                assert_eq!(status, StatusCode::NOT_FOUND, "GET {their_uri}: {answer}");
                assert!(
                    leaks(&answer, other).is_empty(),
                    "GET {their_uri}: {answer}"
                );
                let (status, none) = w.send(me, "GET", &none_uri, None).await?;
                assert_eq!(status, StatusCode::NOT_FOUND, "GET {none_uri}: {none}");
            }
        }
    }
    assert_eq!(tested, 6, "the project GETs served");
    Ok(())
}
