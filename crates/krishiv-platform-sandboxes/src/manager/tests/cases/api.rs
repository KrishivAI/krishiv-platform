// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The public routes over the same bench: who sees what, the pages, and a stop's operation until the manager ends it.

use axum::Router;
use axum::body::Body;
use axum::extract::Request;
use axum::http::{Method, StatusCode, header};
use axum::middleware::Next;
use axum::response::Response;
use krishiv_platform_api::access::{AccessCheck, CheckFuture};
use krishiv_platform_api::denials::Denials;
use krishiv_platform_api::idempotency::Idempotency;
use krishiv_platform_api::{ApiRouter, Caller, FrameConfig, Listener, RouteEntry, RouteTable};
use krishiv_platform_store::queue::housekeeping::BoxFuture;
use krishiv_platform_types::ServicePrincipalId;
use serde_json::Value;
use tower::ServiceExt;

use super::*;
use crate::sandbox_api::{SandboxAccess, SandboxApi, entries, mount};

/// The owner of the bench's sandboxes, a colleague, and who manages the workspace.
const OWNER: Uuid = Uuid::from_u128(3);
const COLLEAGUE: Uuid = Uuid::from_u128(30);
const MANAGER: Uuid = Uuid::from_u128(31);

/// Every caller may use the workspace: the frame's own check has its tests elsewhere.
struct Open;

impl AccessCheck for Open {
    fn check<'a>(
        &'a self,
        _caller: &'a Caller,
        _verb: &'static str,
        _resource_kind: &'static str,
        _entry: &'static RouteEntry,
        _params: &'a [(String, String)],
    ) -> CheckFuture<'a> {
        Box::pin(async { Ok(()) })
    }
}

impl SandboxAccess for Open {
    fn manages<'a>(
        &'a self,
        caller: &'a Caller,
        _workspace: WorkspaceId,
    ) -> BoxFuture<'a, Result<bool, ApiError>> {
        Box::pin(async move { Ok(caller.principal_id == MANAGER) })
    }
}

async fn authenticate(mut request: Request, next: Next) -> Response {
    let id = |request: &Request, name: &str| {
        let text = request.headers().get(name)?.to_str().ok()?;
        text.parse::<Uuid>().ok()
    };
    let org = id(&request, "x-test-org");
    let principal = id(&request, "x-test-principal");
    if let (Some(org_id), Some(principal_id)) = (org, principal) {
        request.extensions_mut().insert(Caller {
            org_id,
            principal_id,
        });
    }
    next.run(request).await
}

struct Answer {
    status: StatusCode,
    location: Option<String>,
    body: Value,
}

impl Answer {
    fn ids(&self) -> Vec<&str> {
        assert_eq!(self.status, StatusCode::OK, "{}", self.body);
        let items = self.body["items"].as_array();
        assert!(items.is_some(), "a list of items: {}", self.body);
        // An item without an id stays in the list, so that a count or a comparison sees it.
        items
            .into_iter()
            .flatten()
            .map(|item| item["id"].as_str().unwrap_or("an item without an id"))
            .collect()
    }
}

impl Bench {
    fn routes(&self) -> Result<Router, Box<dyn Error>> {
        let store = &self.db.store;
        let table = RouteTable::new(entries()).map_err(|p| format!("the route table: {p:?}"))?;
        let router = ApiRouter::<SandboxApi>::new(table, Listener::Public)
            .authenticate(axum::middleware::from_fn(authenticate))
            .access(Arc::new(Open))
            .denials(Denials::new(store.clone(), self.clock.clone()))
            .idempotency(Idempotency::new(store.clone(), self.clock.clone()));
        let api = SandboxApi::new(store.clone(), Arc::new(Open), self.clock.clone());
        Ok(mount(router)?.finish(api, FrameConfig::default())?)
    }

    /// Sends a request to `…/sandboxes{rest}` as `who`.
    async fn send(
        &self,
        method: Method,
        rest: &str,
        who: Uuid,
        idempotency: Option<&str>,
    ) -> Result<Answer, Box<dyn Error>> {
        let uri = format!("/api/v1/w/{}/sandboxes{rest}", self.workspace);
        let mut request = Request::builder()
            .method(method)
            .uri(uri)
            .header("x-test-org", self.org.as_uuid().to_string())
            .header("x-test-principal", who.to_string());
        if let Some(key) = idempotency {
            request = request.header("idempotency-key", key);
        }
        let response = self.routes()?.oneshot(request.body(Body::empty())?).await?;
        let status = response.status();
        let location = response.headers().get(header::LOCATION);
        let location = location
            .map(|l| l.to_str().map(str::to_owned))
            .transpose()?;
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX).await?;
        Ok(Answer {
            status,
            location,
            body: serde_json::from_slice(&bytes)?,
        })
    }

    async fn read(&self, rest: &str, who: Uuid) -> Result<Answer, Box<dyn Error>> {
        self.send(Method::GET, rest, who, None).await
    }

    async fn stop(&self, key: SandboxKey, who: Uuid) -> Result<Answer, Box<dyn Error>> {
        self.send(Method::POST, &format!("/{}:stop", key.id), who, None)
            .await
    }

    /// The state of every stop's operation, oldest first.
    async fn operations(&self) -> Result<Vec<String>, Box<dyn Error>> {
        let mut admin = self.db.connect_admin().await?;
        Ok(sqlx::query_scalar(
            "SELECT state FROM operations WHERE kind = 'sandbox.stop' ORDER BY created_at, id",
        )
        .fetch_all(&mut admin)
        .await?)
    }
}

#[tokio::test]
async fn a_person_sees_their_own_sandboxes_and_a_manager_sees_all() -> TestResult {
    let bench = Bench::new().await?;
    let manager = bench.manager();
    let own = bench.start(&manager, bench.session()).await?;
    let service = ServicePrincipalId::from_uuid(Uuid::from_u128(40));
    let other = CreateSandbox {
        owner: SandboxOwner::ServicePrincipal(service),
        ..bench.task()
    };
    let other = bench.start(&manager, other).await?;
    let (own_id, other_id) = (own.id.to_string(), other.id.to_string());
    // A person keeps its row when removed; an owner with no row is shown as a service principal.
    let mut tx = bench.db.store.organization(bench.org.as_uuid()).await?;
    sqlx::query(
        "INSERT INTO principals (org_id, id, kind, name, name_key, email, email_key)
         VALUES ($1, $2, 'person', 'o', 'o', 'o@example.com', 'o@example.com')",
    )
    .bind(bench.org.as_uuid())
    .bind(OWNER)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;

    assert_eq!(bench.read("", OWNER).await?.ids(), [own_id.as_str()]);
    assert!(bench.read("", COLLEAGUE).await?.ids().is_empty());
    assert_eq!(bench.read("", MANAGER).await?.ids().len(), 2);

    let seen = bench.read(&format!("/{own_id}"), OWNER).await?;
    assert_eq!(seen.status, StatusCode::OK);
    assert_eq!(seen.body["state"], "running");
    assert_eq!(seen.body["profile"], "session");
    assert_eq!(seen.body["requested_by"]["kind"], "notebook");
    assert_eq!(
        seen.body["owner"]["id"],
        PersonId::from_uuid(OWNER).to_string()
    );
    // Somebody else's sandbox and none at all are the same answer.
    let hidden = bench.read(&format!("/{other_id}"), OWNER).await?;
    let none = SandboxId::from_uuid(Uuid::now_v7());
    let absent = bench.read(&format!("/{none}"), OWNER).await?;
    assert_eq!(hidden.status, StatusCode::NOT_FOUND);
    assert_eq!(absent.status, StatusCode::NOT_FOUND);
    assert_eq!(
        hidden.body["error"]["message"],
        absent.body["error"]["message"]
    );

    // The filters narrow what the caller sees and never widen it.
    let tasks = bench.read("?profile=task", MANAGER).await?;
    assert_eq!(tasks.ids(), [other_id.as_str()]);
    let of_service = format!("?owner={service}");
    let owned = bench.read(&of_service, MANAGER).await?;
    assert_eq!(owned.ids(), [other_id.as_str()]);
    assert!(bench.read(&of_service, OWNER).await?.ids().is_empty());
    assert!(
        bench
            .read("?state=stopping", MANAGER)
            .await?
            .ids()
            .is_empty()
    );
    for wrong in ["?profile=app", "?state=gone", "?owner=me", "?colour=red"] {
        let answer = bench.read(wrong, MANAGER).await?;
        assert_eq!(answer.status, StatusCode::BAD_REQUEST, "{wrong}");
    }
    Ok(())
}

#[tokio::test]
async fn another_workspaces_sandboxes_are_not_in_the_answers() -> TestResult {
    let bench = Bench::new().await?;
    let manager = bench.manager();
    let (org, workspace) = workspace(&bench.db, LABELS[1]).await?;
    let foreign = CreateSandbox {
        org,
        workspace,
        ..bench.session()
    };
    let foreign = bench.start(&manager, foreign).await?;
    assert!(bench.read("", MANAGER).await?.ids().is_empty());
    let one = bench.read(&format!("/{}", foreign.id), MANAGER).await?;
    assert_eq!(one.status, StatusCode::NOT_FOUND);
    let stopped = bench.stop(foreign, MANAGER).await?;
    assert_eq!(stopped.status, StatusCode::NOT_FOUND);
    assert_eq!(bench.row(foreign).await?.state, SandboxState::Running);
    Ok(())
}

#[tokio::test]
async fn the_pages_hold_every_sandbox_once_newest_first() -> TestResult {
    let bench = Bench::new().await?;
    let manager = bench.manager();
    let mut made = Vec::new();
    for _ in 0..3 {
        let key = bench.start(&manager, bench.session()).await?;
        made.insert(0, key.id.to_string());
        bench.advance(1);
    }
    let first = bench.read("?page_size=2", OWNER).await?;
    assert_eq!(first.ids(), made[..2]);
    let token = first.body["next_page_token"].as_str().ok_or("no token")?;
    let second = bench
        .read(&format!("?page_size=2&page_token={token}"), OWNER)
        .await?;
    assert_eq!(second.ids(), made[2..]);
    assert!(second.body["next_page_token"].is_null());
    // A token belongs to the filters it was made with.
    let other = format!("?page_size=2&state=running&page_token={token}");
    let other = bench.read(&other, OWNER).await?;
    assert_eq!(other.status, StatusCode::BAD_REQUEST);
    Ok(())
}

#[tokio::test]
async fn a_stops_operation_ends_when_the_sandbox_is_gone() -> TestResult {
    let bench = Bench::new().await?;
    let manager = bench.manager();
    let key = bench.start(&manager, bench.session()).await?;
    let first = bench.stop(key, OWNER).await?;
    assert_eq!(first.status, StatusCode::ACCEPTED, "{}", first.body);
    assert_eq!(first.body["state"], "running");
    let id = first.body["id"].as_str().ok_or("no id")?;
    let location = format!("/api/v1/w/{}/operations/{id}", bench.workspace);
    assert_eq!(first.location.as_deref(), Some(location.as_str()));
    let row = bench.row(key).await?;
    assert_eq!(row.state, SandboxState::Stopping);
    assert_eq!(row.stop, Some(StopReason::Owner));

    // A second stop is the same stop, whoever asks, and keeps the first one's reason.
    let again = bench.stop(key, MANAGER).await?;
    assert_eq!(again.body["id"], first.body["id"]);
    assert_eq!(bench.row(key).await?.stop, Some(StopReason::Owner));

    // The backend fails once: the operation goes on with the sandbox.
    bench.world.state().destroy_errors.push_back(unavailable());
    pass(&manager).await?;
    assert_eq!(bench.operations().await?, ["running"]);
    bench.advance(10);
    pass(&manager).await?;
    assert_eq!(bench.row(key).await?.state, SandboxState::Destroyed);
    assert_eq!(bench.operations().await?, ["succeeded"]);

    // Gone: a stop has nothing left to do and its own operation says so.
    let late = bench.stop(key, OWNER).await?;
    assert_eq!(late.status, StatusCode::ACCEPTED);
    assert_eq!(late.body["state"], "succeeded");
    Ok(())
}

#[tokio::test]
async fn a_stop_joins_one_that_the_manager_began() -> TestResult {
    let bench = Bench::new().await?;
    let manager = bench.manager();
    let key = bench.start(&manager, bench.session()).await?;
    manager.stop(key, StopReason::Idle).await?;
    let answer = bench.stop(key, OWNER).await?;
    assert_eq!(answer.body["state"], "running");
    assert_eq!(bench.row(key).await?.stop, Some(StopReason::Idle));
    // The manager process ends here; the next one finds the operation on the row.
    let next = bench.manager();
    pass(&next).await?;
    assert_eq!(bench.row(key).await?.state, SandboxState::Destroyed);
    assert_eq!(bench.operations().await?, ["succeeded"]);
    Ok(())
}

#[tokio::test]
async fn only_the_owner_and_a_manager_stop_a_sandbox() -> TestResult {
    let bench = Bench::new().await?;
    let manager = bench.manager();
    let key = bench.start(&manager, bench.session()).await?;
    let refused = bench.stop(key, COLLEAGUE).await?;
    assert_eq!(refused.status, StatusCode::NOT_FOUND);
    assert_eq!(bench.row(key).await?.state, SandboxState::Running);
    assert!(bench.operations().await?.is_empty());

    let stopped = bench.stop(key, MANAGER).await?;
    assert_eq!(stopped.status, StatusCode::ACCEPTED);
    assert_eq!(bench.row(key).await?.stop, Some(StopReason::Admin));
    let audited = bench.audited().await?;
    let asked = audited
        .iter()
        .find(|(action, details)| action == "sandbox.stop" && details.contains("accepted"));
    let (_, details) = asked.ok_or_else(|| format!("no record of the stop: {audited:?}"))?;
    assert!(details.contains("admin"), "{details}");
    Ok(())
}

#[tokio::test]
async fn a_repeated_request_has_the_first_ones_answer() -> TestResult {
    let bench = Bench::new().await?;
    let manager = bench.manager();
    let key = bench.start(&manager, bench.session()).await?;
    let rest = format!("/{}:stop", key.id);
    let first = bench
        .send(Method::POST, &rest, OWNER, Some("stop-once"))
        .await?;
    pass(&manager).await?;
    let again = bench
        .send(Method::POST, &rest, OWNER, Some("stop-once"))
        .await?;
    assert_eq!(again.status, StatusCode::ACCEPTED);
    assert_eq!(again.body, first.body);
    assert_eq!(bench.operations().await?.len(), 1);
    Ok(())
}
