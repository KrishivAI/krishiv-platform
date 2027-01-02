// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `PUT .../projects/{project}/bundles/{version}`: who may upload, what is refused, and what is stored.

use std::sync::Arc;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use axum::{Extension, Router};
use krishiv_platform_api::access::{AccessCheck, CheckFuture, HoldsCheck, HoldsFuture};
use krishiv_platform_api::openapi::{Surface, document};
use krishiv_platform_api::{ApiRouter, Caller, FrameConfig, Listener, RouteEntry, RouteTable};
use krishiv_platform_projects::bundles::BUNDLE_BYTES;
use krishiv_platform_projects::reads::version_text;
use krishiv_platform_projects::routes::{Projects, mount_projects, project_entries};
use krishiv_platform_types::{ApiError, PlatformId, WorkspaceId};
use serde_json::Value;
use tower::ServiceExt;

use super::*;

mod apply;
mod deploy;
mod drift;
mod plan;
mod reads;

/// Every caller may use the workspace; `maker` may also make projects in it, and `admin` administers it.
#[derive(Clone, Copy)]
struct Access {
    maker: Option<Uuid>,
    admin: Option<Uuid>,
}

impl AccessCheck for Access {
    fn check<'a>(
        &'a self,
        _caller: &'a Caller,
        verb: &'static str,
        resource_kind: &'static str,
        _entry: &'static RouteEntry,
        _params: &'a [(String, String)],
    ) -> CheckFuture<'a> {
        let allowed = (verb, resource_kind) == ("use", "workspace");
        Box::pin(async move { allowed.then_some(()).ok_or_else(ApiError::not_found) })
    }
}

impl HoldsCheck for Access {
    fn holds<'a>(
        &'a self,
        caller: &'a Caller,
        verb: &'static str,
        resource_kind: &'static str,
        params: &'a [(String, String)],
    ) -> HoldsFuture<'a> {
        let who = Some(caller.principal_id);
        let held = params.iter().any(|(name, _)| name == "ws")
            && match (verb, resource_kind) {
                ("create", "project") => [self.maker, self.admin].contains(&who),
                ("manage", "workspace") => self.admin == who,
                _ => false,
            };
        Box::pin(async move { Ok(held) })
    }
}

/// The routes as `who` calls them.
fn app(w: &World, who: Uuid, maker: Option<Uuid>, limits: Limits) -> TestResult<Router> {
    app_as(w, who, Access { maker, admin: None }, limits)
}

fn app_as(w: &World, who: Uuid, access: Access, limits: Limits) -> TestResult<Router> {
    let access = Arc::new(access);
    let table = RouteTable::new(project_entries()).map_err(|p| format!("{p:?}"))?;
    let router = ApiRouter::new(table, Listener::Public)
        .access(access.clone())
        .authenticate(Extension(Caller {
            org_id: w.org,
            principal_id: who,
        }));
    let projects = Projects::new(w.db.store.clone(), access, limits);
    Ok(mount_projects(router, &projects)?.finish((), FrameConfig::default())?)
}

fn version(tar: &[u8]) -> String {
    version_text(&hash(tar))
}

/// Sends `tar` as `version` of `project`: the status and the error's body, if it is one.
async fn put(
    w: &World,
    app: &Router,
    project: &str,
    version: &str,
    tar: &[u8],
) -> TestResult<(StatusCode, Value)> {
    let ws = WorkspaceId::from_uuid(w.ws);
    // `:` in a path's last segment starts an action, so the name has it encoded.
    let version = version.replace(':', "%3A");
    let request = Request::put(format!(
        "/api/v1/w/{ws}/projects/{project}/bundles/{version}"
    ))
    .header("content-type", "application/x-tar")
    .body(Body::from(tar.to_vec()))?;
    let response = app.clone().oneshot(request).await?;
    let status = response.status();
    let body = to_bytes(response.into_body(), 1 << 20).await?;
    let body = if body.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&body)?
    };
    Ok((status, body))
}

#[tokio::test]
async fn a_holder_of_create_project_uploads_before_the_project_is_there() -> TestResult {
    let w = world().await?;
    let app = app(&w, w.ann, Some(w.ann), ROOMY)?;
    for _ in 0..2 {
        let (status, body) = put(&w, &app, "new", &version(b"tar"), b"tar").await?;
        assert_eq!((status, body), (StatusCode::NO_CONTENT, Value::Null));
    }
    assert_eq!(w.stored().await?, (vec![b"tar".to_vec()], 1));
    Ok(())
}

#[tokio::test]
async fn others_upload_only_where_they_have_or_may_have_a_target() -> TestResult {
    let w = world().await?;
    w.target().await?;
    let ann = app(&w, w.ann, None, ROOMY)?;
    let bob = app(&w, w.bob, None, ROOMY)?;
    let v = version(b"tar");
    // Ann owns `prod` in `sales`.
    assert_eq!(
        put(&w, &ann, "sales", &v, b"tar").await?.0,
        StatusCode::NO_CONTENT
    );
    // To Bob a project that is there, one that is not and a name that cannot be look the same.
    let mut answers = Vec::new();
    for project in ["sales", "nothing", "Not-A-Name", "a%00b"] {
        let (status, mut body) = put(&w, &bob, project, &v, b"tar").await?;
        assert_eq!(status, StatusCode::NOT_FOUND, "{project}");
        if let Some(error) = body["error"].as_object_mut() {
            error.remove("support_id");
        }
        answers.push(body);
    }
    assert!(answers.iter().all(|a| *a == answers[0]), "{answers:?}");
    assert_eq!(w.stored().await?.1, 1);
    // With a target for each person in the project, every member may.
    w.exec(
        "INSERT INTO project_target_names (org_id, workspace_id, id, project_id, name, per_person, created_by) \
         SELECT org_id, workspace_id, $3, id, 'dev', true, $4 FROM projects \
         WHERE org_id = $1 AND workspace_id = $2",
        &[Uuid::new_v4(), w.ann],
        &[],
    )
    .await?;
    assert_eq!(
        put(&w, &bob, "sales", &v, b"tar").await?.0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(w.stored().await?.1, 2);
    Ok(())
}

#[tokio::test]
async fn a_bundle_is_stored_only_under_its_own_hash_and_up_to_one_mebibyte() -> TestResult {
    let w = world().await?;
    let limits = Limits {
        principal: 4 << 20,
        workspace: 4 << 20,
    };
    let app = app(&w, w.ann, Some(w.ann), limits)?;
    let other = version(b"other");
    for (project, version) in [
        ("sales", other.as_str()),
        ("sales", "latest"),
        ("Sales", &version(b"tar")),
        ("a%00b", &version(b"tar")),
    ] {
        let (status, body) = put(&w, &app, project, version, b"tar").await?;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{project} {version}");
        assert_eq!(body["error"]["code"], "invalid_request");
    }
    let (status, body) = put(&w, &app, "sales", &version(b""), b"").await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    let most = vec![7; BUNDLE_BYTES];
    let more = vec![7; BUNDLE_BYTES + 1];
    let (status, _) = put(&w, &app, "sales", &version(&more), &more).await?;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(w.stored().await?, (Vec::new(), 0));
    let (status, body) = put(&w, &app, "sales", &version(&most), &most).await?;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    Ok(())
}

#[tokio::test]
async fn a_full_limit_names_the_quota() -> TestResult {
    let w = world().await?;
    let small = Limits {
        principal: 2,
        ..ROOMY
    };
    let full = Limits {
        workspace: 2,
        ..ROOMY
    };
    for (limits, quota) in [
        (small, "project_storage_principal"),
        (full, "project_storage_workspace"),
    ] {
        let app = app(&w, w.ann, Some(w.ann), limits)?;
        let (status, body) = put(&w, &app, "sales", &version(b"tar"), b"tar").await?;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(body["error"]["code"], "quota_exceeded");
        assert_eq!(body["error"]["details"]["quota"], quota);
        assert_eq!(body["error"]["details"]["limit_bytes"], 2);
    }
    assert_eq!(w.stored().await?, (Vec::new(), 0));
    Ok(())
}

#[test]
fn the_document_says_that_the_body_is_a_tar() -> TestResult {
    let table = RouteTable::new(project_entries()).map_err(|p| format!("{p:?}"))?;
    let doc = document(&table, Surface::Public).map_err(|p| format!("{p:?}"))?;
    let put = &doc["paths"]["/api/v1/w/{ws}/projects/{project}/bundles/{version}"]["put"];
    assert!(put["requestBody"]["content"]["application/x-tar"].is_object());
    Ok(())
}

async fn suffix(w: &World, who: Uuid, body: &'static str) -> TestResult<(StatusCode, Value)> {
    let ws = WorkspaceId::from_uuid(w.ws);
    let request =
        Request::post(format!("/api/v1/w/{ws}/projects:suffix")).body(Body::from(body))?;
    let response = app(w, who, None, ROOMY)?.oneshot(request).await?;
    let status = response.status();
    let body = to_bytes(response.into_body(), 1 << 20).await?;
    Ok((status, serde_json::from_slice(&body)?))
}

/// Adds a principal of `kind` to the organization.
async fn principal(w: &World, kind: &str, name: &str, email: Option<&str>) -> TestResult<Uuid> {
    let id = Uuid::new_v4();
    let mut tx = w.db.store.organization(w.org).await?;
    sqlx::query(
        "INSERT INTO principals (org_id, id, kind, name, name_key, email, email_key) \
         VALUES ($1, $2, $3, $4, lower($4), $5, lower($5))",
    )
    .bind(w.org)
    .bind(id)
    .bind(kind)
    .bind(name)
    .bind(email)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(id)
}

#[tokio::test]
async fn each_gets_a_suffix_of_their_own_and_keeps_it() -> TestResult {
    let w = world().await?;
    let one = principal(&w, "person", "One", Some("First.Last+x@example.com")).await?;
    let two = principal(&w, "person", "Two", Some("firstlast@example.org")).await?;
    // Both ask twice, all at once: two suffixes, and each the same answer both times.
    let (a, b, c, d) = tokio::join!(
        suffix(&w, one, ""),
        suffix(&w, two, ""),
        suffix(&w, one, ""),
        suffix(&w, two, "")
    );
    let (a, b) = (a?, b?);
    assert_eq!((&a, &b), (&c?, &d?));
    assert_eq!((a.0, b.0), (StatusCode::OK, StatusCode::OK));
    let mut both = [a.1["suffix"].clone(), b.1["suffix"].clone()];
    both.sort_by_key(ToString::to_string);
    assert_eq!(both, ["firstlast", "firstlast2"]);
    // A new address changes nothing.
    let mut tx = w.db.store.organization(w.org).await?;
    sqlx::query(
        "UPDATE principals SET email = 'new@example.com', email_key = 'new@example.com' \
         WHERE org_id = $1 AND id = $2",
    )
    .bind(w.org)
    .bind(one)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    assert_eq!(suffix(&w, one, "").await?, a);
    Ok(())
}

#[tokio::test]
async fn a_service_principal_has_a_suffix_and_an_agent_has_none() -> TestResult {
    let w = world().await?;
    let service = principal(&w, "service", "Nightly Deploy", None).await?;
    let (status, body) = suffix(&w, service, "").await?;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, serde_json::json!({"suffix": "nightlydeploy"}));
    let agent = principal(&w, "agent", "Helper", None).await?;
    assert_eq!(suffix(&w, agent, "").await?.0, StatusCode::FORBIDDEN);
    let (status, _) = suffix(&w, w.ann, r#"{"suffix":"bob"}"#).await?;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    Ok(())
}
