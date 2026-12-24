// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! A person's decision on a proposal and the expiry of an undecided one, on a real Postgres.

use std::error::Error;
use std::sync::Arc;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use axum::{Extension, Router};
use krishiv_platform_api::access::{AccessCheck, CheckFuture, HoldsCheck, HoldsFuture};
use krishiv_platform_api::{ApiRouter, Caller, FrameConfig, Listener, RouteEntry, RouteTable};
use krishiv_platform_catalog::proposals::expiry::proposal_work;
use krishiv_platform_catalog::proposals::routes::{Proposals, entries, mount_proposals};
use krishiv_platform_store::queue::housekeeping::Step;
use krishiv_platform_testkit::TestDb;
use krishiv_platform_types::{ContextItemId, PlatformId as _, ProposalId, WorkspaceId};
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

/// The routes' own rights are the access layer's, tested with the program that mounts them.
struct Allow;

impl AccessCheck for Allow {
    fn check<'a>(
        &'a self,
        _: &'a Caller,
        _: &'static str,
        _: &'static str,
        _: &'static RouteEntry,
        _: &'a [(String, String)],
    ) -> CheckFuture<'a> {
        Box::pin(async { Ok(()) })
    }
}

impl HoldsCheck for Allow {
    fn holds<'a>(
        &'a self,
        _: &'a Caller,
        _: &'static str,
        _: &'static str,
        _: &'a [(String, String)],
    ) -> HoldsFuture<'a> {
        Box::pin(async { Ok(true) })
    }
}

struct Ws {
    db: TestDb,
    org: Uuid,
    ws: Uuid,
    person: Uuid,
    agent: Uuid,
}

impl Ws {
    async fn new() -> Result<Self, Box<dyn Error>> {
        let db = TestDb::new().await?;
        let [org, ws, person, agent] = [(); 4].map(|()| Uuid::new_v4());
        let mut tx = db.store.organization(org).await?;
        sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, 'o', 'o')")
            .bind(org)
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO endpoint_labels (region, label) VALUES ('local', $1)")
            .bind(ws.to_string())
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region, state) \
             VALUES ($1, $2, 'Acme', 'acme', $3, 'local', 'active')",
        )
        .bind(org)
        .bind(ws)
        .bind(ws.to_string())
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO principals (org_id, id, kind, name, name_key, email, email_key) VALUES \
             ($1, $2, 'person', 'p', 'p', 'p@example.com', 'p@example.com'), \
             ($1, $3, 'agent', 'a', 'a', NULL, NULL)",
        )
        .bind(org)
        .bind(person)
        .bind(agent)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(Self {
            db,
            org,
            ws,
            person,
            agent,
        })
    }

    fn app(&self, caller: Uuid) -> Result<Router, Box<dyn Error>> {
        let table = RouteTable::new(entries()).map_err(|p| format!("{p:?}"))?;
        let router = ApiRouter::new(table, Listener::Public)
            .access(Arc::new(Allow))
            .authenticate(Extension(Caller {
                org_id: self.org,
                principal_id: caller,
            }));
        let inbox = Proposals::new(self.db.store.clone(), Arc::new(Allow));
        Ok(mount_proposals(router, &inbox)?.finish((), FrameConfig::default())?)
    }

    async fn sql(&self, query: &'static str, id: Uuid) -> TestResult {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        sqlx::query(query).bind(id).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(())
    }

    async fn texts(&self, query: &'static str, id: Uuid) -> Result<Vec<String>, Box<dyn Error>> {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        let texts = sqlx::query_scalar(query)
            .bind(id)
            .fetch_all(&mut *tx)
            .await?;
        tx.rollback().await?;
        Ok(texts)
    }

    /// A context item named `churn`, at version 1.
    async fn item(&self) -> Result<Uuid, Box<dyn Error>> {
        let id = Uuid::now_v7();
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        sqlx::query(
            "INSERT INTO context_items (org_id, workspace_id, id, name, name_key, kind, document, source, \
             version, created_by) \
             VALUES ($1, $2, $3, 'churn', 'churn', 'term', \
             '{\"kind\":\"term\",\"definition\":\"old\",\"synonyms\":[]}', 'team', 1, $4)",
        )
        .bind(self.org)
        .bind(self.ws)
        .bind(id)
        .bind(self.person)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(id)
    }

    /// An open proposal of the agent to call `operation` with `arguments`.
    async fn proposal(&self, operation: &str, arguments: Value) -> Result<Uuid, Box<dyn Error>> {
        let id = Uuid::now_v7();
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        sqlx::query(
            "INSERT INTO proposals (org_id, workspace_id, id, kind, proposer_id, proposer_name, source, summary, \
             target, object_type, object_id, verb, payload, payload_sha256, payload_bytes, expires_at) \
             VALUES ($1, $2, $3, 'api', $4, 'helper', 'mcp', $3::text, $5, 'workspace', $7, 'manage', $6, \
             decode(repeat('00', 32), 'hex'), 2, now() + interval '1 day')",
        )
        .bind(self.org)
        .bind(self.ws)
        .bind(id)
        .bind(self.agent)
        .bind(operation)
        .bind(arguments)
        .bind(WorkspaceId::from_uuid(self.ws).to_string())
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(id)
    }

    fn arguments(&self, item: Uuid, rest: &Value) -> Value {
        let mut arguments = json!({"path": {
            "ws": WorkspaceId::from_uuid(self.ws), "item": ContextItemId::from_uuid(item)}});
        if let (Some(into), Some(from)) = (arguments.as_object_mut(), rest.as_object()) {
            into.extend(from.clone());
        }
        arguments
    }

    async fn decide(
        &self,
        caller: Uuid,
        proposal: Uuid,
        action: &str,
    ) -> Result<(StatusCode, Value), Box<dyn Error>> {
        let uri = format!(
            "/api/v1/w/{}/proposals/{}:{action}",
            WorkspaceId::from_uuid(self.ws),
            ProposalId::from_uuid(proposal)
        );
        let request = Request::builder()
            .method(Method::POST)
            .uri(uri)
            .body(Body::empty())?;
        let response = self.app(caller)?.oneshot(request).await?;
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), 1 << 20).await?;
        Ok((status, serde_json::from_slice(&bytes)?))
    }

    async fn get(&self, rest: &str) -> Result<(StatusCode, Value), Box<dyn Error>> {
        let uri = format!(
            "/api/v1/w/{}/proposals{rest}",
            WorkspaceId::from_uuid(self.ws)
        );
        let request = Request::builder().uri(uri).body(Body::empty())?;
        let response = self.app(self.person)?.oneshot(request).await?;
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), 1 << 20).await?;
        Ok((status, serde_json::from_slice(&bytes)?))
    }

    async fn state(&self, proposal: Uuid) -> Result<Vec<String>, Box<dyn Error>> {
        self.texts("SELECT state FROM proposals WHERE id = $1", proposal)
            .await
    }

    async fn events(&self, proposal: Uuid) -> Result<Vec<String>, Box<dyn Error>> {
        self.texts(
            "SELECT type FROM outbox WHERE subject_id = $1 ORDER BY seq",
            proposal,
        )
        .await
    }
}

fn change() -> Value {
    json!({"body": {"name": "churn", "source": "team", "document":
        {"kind": "term", "definition": "new", "synonyms": []}}, "if_match": "\"1\""})
}

const DEFINITION: &str = "SELECT document->>'definition' FROM context_items WHERE id = $1";

#[tokio::test]
async fn an_accepted_proposal_is_applied_once_as_the_approver() -> TestResult {
    let w = Ws::new().await?;
    let item = w.item().await?;
    let proposal = w
        .proposal("update_context_item", w.arguments(item, &change()))
        .await?;
    let (status, body) = w.decide(w.person, proposal, "accept").await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["state"], "applied", "{body}");
    assert_eq!(w.texts(DEFINITION, item).await?, ["new"]);
    assert_eq!(
        w.events(proposal).await?,
        ["proposal.approved", "proposal.applied"]
    );
    // The approval is the principal's and the change the agent's.
    let actor = w
        .texts(
            "SELECT actor_kind FROM audit_records WHERE action = 'proposal.apply' AND $1::uuid IS NOT NULL",
            proposal,
        )
        .await?;
    assert_eq!(actor, ["agent"]);
    let (status, body) = w.decide(w.person, proposal, "accept").await?;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(
        body["error"]["class"], "KRISHIV_PROPOSAL_NOT_APPROVABLE",
        "{body}"
    );
    Ok(())
}

#[tokio::test]
async fn an_accepted_delete_removes_the_item() -> TestResult {
    let w = Ws::new().await?;
    let item = w.item().await?;
    let proposal = w
        .proposal("delete_context_item", w.arguments(item, &json!({})))
        .await?;
    let (status, body) = w.decide(w.person, proposal, "accept").await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["state"], "applied", "{body}");
    assert!(w.texts(DEFINITION, item).await?.is_empty());
    Ok(())
}

#[tokio::test]
async fn a_change_the_operation_refuses_fails_and_changes_nothing() -> TestResult {
    let w = Ws::new().await?;
    let item = w.item().await?;
    let stale = json!({"if_match": "\"9\""});
    let mut wrong_workspace = w.arguments(item, &json!({}));
    wrong_workspace["path"]["ws"] = json!(WorkspaceId::from_uuid(Uuid::new_v4()));
    let cases = [
        ("delete_context_item", w.arguments(item, &stale)),
        ("delete_context_item", wrong_workspace),
        (
            "delete_context_item",
            w.arguments(Uuid::new_v4(), &json!({})),
        ),
        (
            "update_context_item",
            w.arguments(item, &json!({"body": {"name": 1}})),
        ),
        ("update_context_item", w.arguments(item, &json!({}))),
        ("delete_context_item", json!({"nothing": true})),
        ("start_compute", w.arguments(item, &json!({}))),
    ];
    for (operation, arguments) in cases {
        let proposal = w.proposal(operation, arguments.clone()).await?;
        let (status, body) = w.decide(w.person, proposal, "accept").await?;
        assert_eq!(status, StatusCode::OK, "{arguments}: {body}");
        assert_eq!(body["state"], "failed", "{arguments}: {body}");
        assert!(body["error_class"].is_string(), "{arguments}: {body}");
        assert_eq!(
            w.events(proposal).await?,
            ["proposal.approved", "proposal.failed"]
        );
    }
    assert_eq!(w.texts(DEFINITION, item).await?, ["old"]);
    Ok(())
}

/// A server failure while the change is made is no decision: the whole acceptance is rolled back.
#[tokio::test]
async fn a_server_failure_while_applying_leaves_the_proposal_open() -> TestResult {
    let w = Ws::new().await?;
    let item = w.item().await?;
    let proposal = w
        .proposal("delete_context_item", w.arguments(item, &json!({})))
        .await?;
    let mut admin = w.db.connect_admin().await?;
    sqlx::query("ALTER TABLE context_items RENAME TO context_items_away")
        .execute(&mut admin)
        .await?;
    let (status, body) = w.decide(w.person, proposal, "accept").await?;
    assert!(status.is_server_error(), "{status}: {body}");
    sqlx::query("ALTER TABLE context_items_away RENAME TO context_items")
        .execute(&mut admin)
        .await?;
    assert_eq!(w.state(proposal).await?, ["open"]);
    assert!(w.events(proposal).await?.is_empty());
    assert_eq!(w.texts(DEFINITION, item).await?, ["old"]);
    Ok(())
}

#[tokio::test]
async fn only_a_person_decides_and_only_on_an_open_proposal() -> TestResult {
    let w = Ws::new().await?;
    let item = w.item().await?;
    let proposal = w
        .proposal("delete_context_item", w.arguments(item, &json!({})))
        .await?;
    for action in ["accept", "reject"] {
        let (status, body) = w.decide(w.agent, proposal, action).await?;
        assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
        let (status, body) = w.decide(w.person, Uuid::new_v4(), action).await?;
        assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    }
    assert_eq!(w.state(proposal).await?, ["open"]);
    let (status, body) = w.decide(w.person, proposal, "reject").await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["state"], "rejected", "{body}");
    assert_eq!(w.events(proposal).await?, ["proposal.rejected"]);
    let (status, body) = w.decide(w.person, proposal, "accept").await?;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(w.texts(DEFINITION, item).await?, ["old"]);
    Ok(())
}

#[tokio::test]
async fn an_undecided_proposal_expires() -> TestResult {
    let w = Ws::new().await?;
    let lapsed = w.proposal("delete_context_item", json!({})).await?;
    let waiting = w.proposal("delete_context_item", json!({"a": 1})).await?;
    w.sql(
        "UPDATE proposals SET expires_at = now() - interval '1 second' WHERE id = $1",
        lapsed,
    )
    .await?;
    // Past its time, before the housekeeping reaches it: it takes no decision.
    let (status, body) = w.decide(w.person, lapsed, "accept").await?;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    let work = proposal_work(&w.db.store);
    let work = work.first().ok_or("the work")?;
    let mut steps = 0;
    loop {
        let mut tx = w.db.store.cross_organization().await?;
        let step = work.run(&mut tx, jiff::Timestamp::now()).await?;
        tx.commit().await?;
        if step == Step::Done {
            break;
        }
        steps += 1;
    }
    assert_eq!(steps, 1);
    assert_eq!(w.state(lapsed).await?, ["expired"]);
    assert_eq!(w.state(waiting).await?, ["open"]);
    assert_eq!(w.events(lapsed).await?, ["proposal.expired"]);
    Ok(())
}

/// More rows than one read takes, of which the caller sees few: a walk of the pages finds each of those once.
#[tokio::test]
async fn the_pages_of_a_sparse_inbox_show_each_proposal_once() -> TestResult {
    let w = Ws::new().await?;
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    sqlx::query(
        "INSERT INTO proposals (org_id, workspace_id, id, kind, proposer_id, proposer_name, source, summary, \
         target, object_type, object_id, verb, payload, payload_sha256, payload_bytes, created_at, expires_at) \
         SELECT $1, $2, gen_random_uuid(), 'api', $3, 'helper', 'mcp', n::text, 'delete_context_item', \
         'workspace', $4, CASE WHEN n % 100 = 50 THEN 'manage' ELSE 'use' END, '{}', \
         decode(lpad(to_hex(n), 64, '0'), 'hex'), 2, now() - make_interval(secs => n), now() + interval '1 day' \
         FROM generate_series(1, 1100) AS n",
    )
    .bind(w.org)
    .bind(w.ws)
    .bind(w.agent)
    .bind(WorkspaceId::from_uuid(w.ws).to_string())
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    for size in [4, 50] {
        let mut seen = Vec::new();
        let mut query = format!("?page_size={size}");
        let mut last = false;
        for _ in 0..20 {
            let (status, body) = w.get(&query).await?;
            assert_eq!(status, StatusCode::OK, "{body}");
            for item in body["items"].as_array().ok_or("items")? {
                seen.push(
                    item["summary"]
                        .as_str()
                        .ok_or("a summary")?
                        .parse::<u32>()?,
                );
            }
            let Some(next) = body["next_page_token"].as_str() else {
                last = true;
                break;
            };
            query = format!("?page_size={size}&page_token={next}");
        }
        let want: Vec<u32> = (0..11).map(|n| n * 100 + 50).collect();
        assert!(
            last,
            "page_size {size}: the walk did not reach the last page"
        );
        assert_eq!(seen, want, "page_size {size}");
    }
    Ok(())
}

#[tokio::test]
async fn a_proposal_of_another_workspace_is_absent() -> TestResult {
    let w = Ws::new().await?;
    let proposal = w.proposal("delete_context_item", json!({})).await?;
    let other = Uuid::new_v4();
    let mut tx = w.db.store.organization(w.org).await?;
    sqlx::query("INSERT INTO endpoint_labels (region, label) VALUES ('local', $1)")
        .bind(other.to_string())
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region, state) \
         VALUES ($1, $2, 'Other', 'other', $3, 'local', 'active')",
    )
    .bind(w.org)
    .bind(other)
    .bind(other.to_string())
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    let there = Ws { ws: other, ..w };
    let one = format!("/{}", ProposalId::from_uuid(proposal));
    let (status, body) = there.get(&one).await?;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    let (status, body) = there.get("").await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["items"], json!([]), "{body}");
    for action in ["accept", "reject"] {
        let (status, body) = there.decide(there.person, proposal, action).await?;
        assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    }
    Ok(())
}

/// A stored object that is not this workspace is not accepted, and the proposal stays open.
#[tokio::test]
async fn a_proposal_for_another_object_is_not_accepted() -> TestResult {
    let w = Ws::new().await?;
    let proposal = w.proposal("delete_context_item", json!({})).await?;
    w.sql(
        "UPDATE proposals SET object_id = 'w' WHERE id = $1",
        proposal,
    )
    .await?;
    let (status, body) = w.decide(w.person, proposal, "accept").await?;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(w.state(proposal).await?, ["open"]);
    Ok(())
}
