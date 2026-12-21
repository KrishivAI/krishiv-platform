// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The declared cost tag keys through the frame on a real Postgres. The gate lets every caller through here: who
//! may call is the route table's (`manage` on the organization for the `PUT`), checked below on the entries.

use std::error::Error;
use std::sync::Arc;

use axum::Extension;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use jiff::Timestamp;
use krishiv_platform_api::access::{AccessCheck, CheckFuture};
use krishiv_platform_api::idempotency::Idempotency;
use krishiv_platform_api::{
    ApiRouter, Caller, Credential, FrameConfig, Listener, RouteEntry, RouteTable,
};
use krishiv_platform_cost::tags::{self, COST_TAGS, COST_TAGS_PUT};
use krishiv_platform_store::cost_tags;
use krishiv_platform_testkit::{ManualClock, TestDb};
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

struct Allow;

impl AccessCheck for Allow {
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

struct Answer {
    status: StatusCode,
    etag: Option<String>,
    body: Value,
}

async fn organization(db: &TestDb, kind: &str) -> Result<Caller, Box<dyn Error>> {
    let caller = Caller {
        org_id: Uuid::new_v4(),
        principal_id: Uuid::new_v4(),
    };
    let email = (kind == "person").then(|| "a@x".to_owned());
    let mut tx = db.store.organization(caller.org_id).await?;
    sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, 'o', 'o')")
        .bind(caller.org_id)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO principals (org_id, id, kind, name, name_key, email, email_key) \
         VALUES ($1, $2, $3, 'a', 'a', $4, $4)",
    )
    .bind(caller.org_id)
    .bind(caller.principal_id)
    .bind(kind)
    .bind(email)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(caller)
}

async fn call(
    db: &TestDb,
    caller: Caller,
    body: Option<Value>,
    if_match: Option<&str>,
) -> Result<Answer, Box<dyn Error>> {
    let table = RouteTable::new(tags::entries()).map_err(|p| format!("{p:?}"))?;
    let clock = Arc::new(ManualClock::at(Timestamp::now()));
    let router = ApiRouter::new(table, Listener::Public)
        .access(Arc::new(Allow))
        .idempotency(Idempotency::new(db.store.clone(), clock))
        .authenticate(Extension(caller));
    let app = tags::mount(router, &db.store)
        .and_then(|r| r.finish(db.store.clone(), FrameConfig::default()))
        .map_err(|e| format!("{e:?}"))?;
    let mut request = Request::builder()
        .method(if body.is_some() { "PUT" } else { "GET" })
        .uri("/api/v1/org/cost-tags")
        .header("authorization", "Bearer test");
    if let Some(tag) = if_match {
        request = request.header(header::IF_MATCH, tag);
    }
    let request = match body {
        Some(body) => request
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))?,
        None => request.body(Body::empty())?,
    };
    let response = app.oneshot(request).await?;
    let status = response.status();
    let etag = response
        .headers()
        .get(header::ETAG)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20).await?;
    Ok(Answer {
        status,
        etag,
        body: serde_json::from_slice(&bytes)?,
    })
}

/// The organization's records of the action: principal kind, and the changes as JSON.
async fn records(db: &TestDb, org: Uuid) -> Result<Vec<(String, Value)>, Box<dyn Error>> {
    let mut tx = db.store.organization(org).await?;
    let rows: Vec<(String, String)> = sqlx::query_as(
        "SELECT principal_kind, changes::text FROM org_audit_records \
         WHERE action = 'cost_tag.declare' ORDER BY insert_order",
    )
    .fetch_all(&mut *tx)
    .await?;
    rows.into_iter()
        .map(|(kind, changes)| Ok((kind, serde_json::from_str(&changes)?)))
        .collect()
}

#[test]
fn anyone_of_the_organization_reads_and_an_admin_writes() {
    let needs = |entry: &RouteEntry| match entry.credential {
        Credential::Needs {
            verb,
            resource_kind,
        } => Some((verb, resource_kind)),
        _ => None,
    };
    assert_eq!(needs(&COST_TAGS), Some(("use", "organization")));
    assert_eq!(needs(&COST_TAGS_PUT), Some(("manage", "organization")));
}

#[tokio::test]
async fn the_list_is_read_replaced_and_recorded() -> TestResult {
    let db = TestDb::new().await?;
    let admin = organization(&db, "person").await?;

    let empty = call(&db, admin, None, None).await?;
    assert_eq!(empty.status, StatusCode::OK);
    assert_eq!(empty.etag.as_deref(), Some("\"0\""));
    assert_eq!(
        empty.body,
        json!({ "keys": [], "built_in": ["query_tag"], "version": 0 })
    );

    let list = json!({ "keys": [
        { "key": "project", "description": "The project that pays" },
        { "key": "env" },
    ] });
    let first = call(&db, admin, Some(list.clone()), Some("\"0\"")).await?;
    assert_eq!(first.status, StatusCode::OK, "{}", first.body);
    assert_eq!(first.etag.as_deref(), Some("\"1\""));
    assert_eq!(first.body["keys"][1]["description"], json!(""));

    // The same list again writes nothing: no version, no record.
    let again = call(&db, admin, Some(list), None).await?;
    assert_eq!(again.body["version"], json!(1));

    let second = call(
        &db,
        admin,
        Some(json!({ "keys": [{ "key": "env" }] })),
        None,
    )
    .await?;
    assert_eq!(second.body["version"], json!(2));
    assert_eq!(call(&db, admin, None, None).await?.body, second.body);

    let records = records(&db, admin.org_id).await?;
    assert_eq!(records.len(), 2);
    assert!(records.iter().all(|(kind, _)| kind == "person"));
    assert!(records[1].1.to_string().contains("The project that pays"));
    Ok(())
}

#[tokio::test]
async fn a_stale_version_is_refused_and_leaves_no_row() -> TestResult {
    let db = TestDb::new().await?;
    let admin = organization(&db, "person").await?;
    let list = json!({ "keys": [{ "key": "project" }] });
    let stale = call(&db, admin, Some(list), Some("\"3\"")).await?;
    assert_eq!(stale.status, StatusCode::PRECONDITION_FAILED);
    let mut tx = db.store.organization(admin.org_id).await?;
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM org_settings")
        .fetch_one(&mut *tx)
        .await?;
    assert_eq!(rows, 0);
    Ok(())
}

#[tokio::test]
async fn a_bad_list_names_every_entry_and_writes_nothing() -> TestResult {
    let db = TestDb::new().await?;
    let admin = organization(&db, "person").await?;
    let bad = json!({ "keys": [
        { "key": "project", "description": "a\u{7}b" },
        { "key": "Project" },
        { "key": "project" },
        { "key": "query_tag" },
    ] });
    let answer = call(&db, admin, Some(bad), None).await?;
    assert_eq!(answer.status, StatusCode::BAD_REQUEST);
    let text = answer.body.to_string();
    for field in [
        "keys[0].description",
        "keys[1].key",
        "keys[2].key",
        "keys[3].key",
    ] {
        assert!(text.contains(field), "{field}: {text}");
    }
    let many: Vec<Value> = (0..11).map(|n| json!({ "key": format!("k{n}") })).collect();
    let answer = call(&db, admin, Some(json!({ "keys": many })), None).await?;
    assert_eq!(answer.status, StatusCode::BAD_REQUEST);
    assert!(answer.body.to_string().contains("at most 10 keys"));
    assert_eq!(
        call(&db, admin, None, None).await?.body["version"],
        json!(0)
    );
    Ok(())
}

#[tokio::test]
async fn a_service_principal_is_recorded_as_one() -> TestResult {
    let db = TestDb::new().await?;
    let admin = organization(&db, "service").await?;
    let list = json!({ "keys": [{ "key": "project" }] });
    let answer = call(&db, admin, Some(list), None).await?;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
    let records = records(&db, admin.org_id).await?;
    assert_eq!(records[0].0, "service");
    Ok(())
}

#[tokio::test]
async fn two_first_changes_wait_for_each_other_and_another_organization_sees_neither() -> TestResult
{
    let db = TestDb::new().await?;
    let (admin, other) = (
        organization(&db, "person").await?,
        organization(&db, "person").await?,
    );
    let put = |key: &str| {
        call(
            &db,
            admin,
            Some(json!({ "keys": [{ "key": key }] })),
            Some("\"0\""),
        )
    };
    let (a, b) = tokio::join!(put("a"), put("b"));
    let mut statuses = [a?.status, b?.status];
    statuses.sort();
    assert_eq!(statuses, [StatusCode::OK, StatusCode::PRECONDITION_FAILED]);
    assert_eq!(call(&db, other, None, None).await?.body["keys"], json!([]));
    Ok(())
}

#[tokio::test]
async fn a_workspace_transaction_reads_its_organizations_list() -> TestResult {
    let db = TestDb::new().await?;
    let admin = organization(&db, "person").await?;
    let list = json!({ "keys": [{ "key": "project" }] });
    call(&db, admin, Some(list), None).await?;
    let mut tx = db.store.workspace(admin.org_id, Uuid::new_v4()).await?;
    let declared = cost_tags::declared(&mut tx, admin.org_id).await?;
    assert!(declared.counts("project"));
    assert_eq!(declared.version, 1);
    Ok(())
}
