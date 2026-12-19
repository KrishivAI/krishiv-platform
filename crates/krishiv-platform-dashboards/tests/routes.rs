// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The saved query and dashboard routes over HTTP on a real Postgres: the life of an object, its versions, their
//! difference and a restore; `If-Match`; the pages; and who sees what: another person's object is absent to read and
//! `403` to change for a reader, and another workspace's is absent to its admin too.

use std::error::Error;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use axum::{Extension, Router};
use krishiv_platform_api::access::{AccessCheck, CheckFuture, HoldsCheck, HoldsFuture};
use krishiv_platform_api::{
    ApiRouter, Caller, FrameConfig, Listener, RouteEntry, RouteTable, store_error,
};
use krishiv_platform_dashboards::routes::{Dashboards, entries, mount};
use krishiv_platform_store::roles::Role;
use krishiv_platform_store::{Store, StoreConfig};
use krishiv_platform_testkit::TestDb;
use krishiv_platform_types::{PersonId, PlatformId, WorkspaceId};
use serde_json::{Value, json};
use sqlx::Connection as _;
use tower::ServiceExt;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

const ADMIN: &[&str] = &["read", "write", "manage"];

struct Fixture {
    db: TestDb,
    org: Uuid,
    ws: Uuid,
    other_ws: Uuid,
    me: Caller,
    other: Caller,
}

impl Fixture {
    async fn new() -> Result<Self, Box<dyn Error>> {
        let db = TestDb::new().await?;
        let (org, ws, other_ws) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let mut tx = db.store.organization(org).await?;
        sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, 'o', 'o')")
            .bind(org)
            .execute(&mut *tx)
            .await?;
        for (id, name) in [(ws, "one"), (other_ws, "two")] {
            sqlx::query("INSERT INTO endpoint_labels (region, label) VALUES ('local', $1)")
                .bind(name)
                .execute(&mut *tx)
                .await?;
            sqlx::query(
                "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region) \
                 VALUES ($1, $2, $3, $3, $3, 'local')",
            )
            .bind(org)
            .bind(id)
            .bind(name)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        let caller = || Caller {
            org_id: org,
            principal_id: Uuid::new_v4(),
        };
        Ok(Self {
            db,
            org,
            ws,
            other_ws,
            me: caller(),
            other: caller(),
        })
    }

    /// The database through a pool of one connection.
    fn one_connection(&self) -> Store {
        Store::connect_lazy(&StoreConfig {
            app: self.db.options(Role::App),
            cross_org: self.db.options(Role::CrossOrg),
            position: self.db.options(Role::Position),
            housekeeping: self.db.options(Role::Housekeeping),
            app_max_connections: 1,
            cross_org_max_connections: 1,
            acquire_timeout: Duration::from_secs(5),
        })
    }

    fn path(&self, collection: &str) -> String {
        format!("/api/v1/w/{}/{collection}", WorkspaceId::from_uuid(self.ws))
    }

    /// Makes every kept version older than the minute in which a save replaces it.
    async fn a_minute_later(&self) -> TestResult {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        sqlx::query(
            "UPDATE object_versions SET started_at = started_at - interval '61 seconds' \
             WHERE org_id = $1 AND workspace_id = $2",
        )
        .bind(self.org)
        .bind(self.ws)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }
}

/// Allows every request: which objects a caller sees is the module's rule, under test here.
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

/// Holds these verbs on every saved query and dashboard of every workspace. It takes a connection to answer, as the role
/// check does: the routes' pool has one, so a route that asks inside its transaction times out.
struct Holds(Store, &'static [&'static str]);

impl HoldsCheck for Holds {
    fn holds<'a>(
        &'a self,
        caller: &'a Caller,
        verb: &'static str,
        resource_kind: &'static str,
        params: &'a [(String, String)],
    ) -> HoldsFuture<'a> {
        let in_workspace = params
            .iter()
            .any(|(k, v)| k == "ws" && v.starts_with("ws_"));
        let held = in_workspace
            && matches!(resource_kind, "saved_query" | "dashboard")
            && self.1.contains(&verb);
        Box::pin(async move {
            let tx = self
                .0
                .organization(caller.org_id)
                .await
                .map_err(store_error)?;
            tx.rollback().await.map_err(store_error)?;
            Ok(held)
        })
    }
}

/// The routes as `caller`, who holds `verbs` beyond their own objects.
fn app(
    f: &Fixture,
    caller: Caller,
    verbs: &'static [&'static str],
) -> Result<Router, Box<dyn Error>> {
    let table = RouteTable::new(entries()).map_err(|p| format!("{p:?}"))?;
    let router = ApiRouter::new(table, Listener::Public)
        .access(Arc::new(Allow))
        .authenticate(Extension(caller));
    let store = f.one_connection();
    let api = Dashboards::new(store.clone(), Arc::new(Holds(store, verbs)));
    Ok(mount(router, &api)?.finish((), FrameConfig::default())?)
}

struct Reply {
    status: StatusCode,
    etag: Option<String>,
    location: Option<String>,
    body: Value,
}

impl Reply {
    fn class(&self) -> &str {
        self.body["error"]["class"].as_str().unwrap_or_default()
    }

    fn id(&self) -> &str {
        self.body["id"].as_str().unwrap_or_default()
    }
}

async fn send(
    app: &Router,
    method: &str,
    uri: &str,
    body: Option<Value>,
    if_match: Option<&str>,
) -> Result<Reply, Box<dyn Error>> {
    let mut request = Request::builder().method(method).uri(uri);
    if let Some(tag) = if_match {
        request = request.header(header::IF_MATCH, tag);
    }
    let request = match body {
        Some(b) => request
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(serde_json::to_vec(&b)?))?,
        None => request.body(Body::empty())?,
    };
    let response = app.clone().oneshot(request).await?;
    let text = |name| {
        response
            .headers()
            .get(name)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned)
    };
    let (status, etag, location) = (
        response.status(),
        text(header::ETAG),
        text(header::LOCATION),
    );
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 22).await?;
    let body = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes)?
    };
    Ok(Reply {
        status,
        etag,
        location,
        body,
    })
}

async fn get(app: &Router, uri: &str) -> Result<Reply, Box<dyn Error>> {
    send(app, "GET", uri, None, None).await
}

fn query(sql: &str) -> Value {
    json!({"version": 1, "title": "Revenue", "sql": sql})
}

fn board(title: &str, saved_query: &str) -> Value {
    json!({
        "version": 1,
        "title": title,
        "panels": [{
            "id": "revenue", "title": "Revenue", "grid": {"x": 0, "y": 0, "w": 6, "h": 4},
            "source": {"type": "saved_query", "name": saved_query},
            "viz": {"type": "line", "x": "day", "y": ["amount"]}
        }]
    })
}

async fn make(
    app: &Router,
    collection: &str,
    name: &str,
    document: Value,
) -> Result<Reply, Box<dyn Error>> {
    let body = json!({"name": name, "document": document});
    send(app, "POST", collection, Some(body), None).await
}

#[tokio::test]
async fn the_life_of_a_dashboard() -> TestResult {
    let f = Fixture::new().await?;
    let app = app(&f, f.me, &[])?;
    let (queries, boards) = (f.path("saved-queries"), f.path("dashboards"));
    let made = make(&app, &queries, "revenue", query("SELECT 1")).await?;
    assert_eq!(made.status, StatusCode::CREATED, "{}", made.body);
    assert!(made.id().starts_with("sqry_"), "{}", made.body);

    let made = make(&app, &boards, "sales", board("Sales", "revenue")).await?;
    assert_eq!(made.status, StatusCode::CREATED, "{}", made.body);
    assert!(made.id().starts_with("dash_"), "{}", made.body);
    assert_eq!(made.etag.as_deref(), Some("\"1\""));
    let uri = format!("{boards}/{}", made.id());
    assert_eq!(made.location.as_deref(), Some(uri.as_str()));
    let me = PersonId::from_uuid(f.me.principal_id).to_string();
    assert_eq!(made.body["created_by"]["id"], me.as_str());

    let read = get(&app, &uri).await?;
    assert_eq!((read.status, &read.body), (StatusCode::OK, &made.body));

    let change = json!({"document": board("Sales 2", "revenue"), "note": "new title"});
    let saved = send(&app, "PATCH", &uri, Some(change.clone()), Some("\"1\"")).await?;
    assert_eq!(saved.status, StatusCode::OK, "{}", saved.body);
    assert_eq!(saved.etag.as_deref(), Some("\"2\""));
    assert_eq!(saved.body["document"]["title"], "Sales 2");
    let stale = send(&app, "PATCH", &uri, Some(change), Some("\"1\"")).await?;
    assert_eq!(stale.status, StatusCode::PRECONDITION_FAILED);

    let taken = make(&app, &boards, "sales", board("Again", "revenue")).await?;
    assert_eq!(taken.status, StatusCode::CONFLICT);
    assert_eq!(taken.class(), "KRISHIV_OBJECT_NAME_TAKEN");

    let stale = send(&app, "DELETE", &uri, None, Some("\"1\"")).await?;
    assert_eq!(stale.status, StatusCode::PRECONDITION_FAILED);
    let gone = send(&app, "DELETE", &uri, None, Some("\"2\"")).await?;
    assert_eq!(gone.status, StatusCode::NO_CONTENT);
    for uri in [uri.clone(), format!("{uri}/versions")] {
        let absent = get(&app, &uri).await?;
        assert_eq!(absent.status, StatusCode::NOT_FOUND);
        assert_eq!(absent.class(), "KRISHIV_DASHBOARD_NOT_FOUND");
    }
    Ok(())
}

#[tokio::test]
async fn versions_their_difference_and_a_restore() -> TestResult {
    let f = Fixture::new().await?;
    let app = app(&f, f.me, &[])?;
    let queries = f.path("saved-queries");
    let first = "SELECT day,\n  sum(amount) AS amount\nFROM orders\nGROUP BY day";
    let made = make(&app, &queries, "revenue", query(first)).await?;
    let uri = format!("{queries}/{}", made.id());
    f.a_minute_later().await?;
    let second = first.replace("sum(amount)", "sum(net)");
    let change = json!({"document": query(&second), "note": "net"});
    send(&app, "PATCH", &uri, Some(change), None).await?;

    let diff = get(&app, &format!("{uri}/diff?from=1")).await?;
    assert_eq!(diff.status, StatusCode::OK, "{}", diff.body);
    assert_eq!(
        (&diff.body["from"], &diff.body["to"]),
        (&json!(1), &json!(2))
    );
    let changes = diff.body["changes"].as_array().ok_or("no changes")?;
    assert_eq!(changes.len(), 1, "{changes:?}");
    assert_eq!(
        (&changes[0]["path"], &changes[0]["kind"]),
        (&json!("/sql"), &json!("changed"))
    );
    assert_eq!(
        changes[0]["lines"][1],
        json!({"kind": "removed", "before": 2, "text": "  sum(amount) AS amount"})
    );

    // Right after the save, by the same person: the restore still keeps version 2.
    let stale = send(
        &app,
        "POST",
        &format!("{uri}:restore"),
        Some(json!({"number": 1})),
        Some("\"1\""),
    )
    .await?;
    assert_eq!(stale.status, StatusCode::PRECONDITION_FAILED);
    let body = json!({"number": 1, "note": "back to gross"});
    let back = send(
        &app,
        "POST",
        &format!("{uri}:restore"),
        Some(body),
        Some("\"2\""),
    )
    .await?;
    assert_eq!(back.status, StatusCode::OK, "{}", back.body);
    assert_eq!(back.body["document"]["sql"], first);
    assert_eq!(back.etag.as_deref(), Some("\"3\""));
    let two = get(&app, &format!("{uri}/versions/2")).await?;
    assert_eq!(two.body["document"]["sql"], second.as_str());
    assert_eq!(two.body["note"], "net");

    let newest = get(&app, &format!("{uri}/versions?page_size=2")).await?;
    let numbers = |page: &Reply| -> Vec<Value> {
        page.body["items"]
            .as_array()
            .map(|items| items.iter().map(|v| v["number"].clone()).collect())
            .unwrap_or_default()
    };
    assert_eq!(numbers(&newest), [3, 2], "{}", newest.body);
    let token = newest.body["next_page_token"]
        .as_str()
        .ok_or("no next page")?;
    let rest = get(
        &app,
        &format!("{uri}/versions?page_size=2&page_token={token}"),
    )
    .await?;
    assert_eq!(numbers(&rest), [1], "{}", rest.body);

    for path in ["versions/4", "versions/0", "versions/x", "diff?from=9"] {
        let absent = get(&app, &format!("{uri}/{path}")).await?;
        assert_eq!(absent.status, StatusCode::NOT_FOUND, "{path}");
        assert_eq!(absent.class(), "KRISHIV_OBJECT_VERSION_NOT_FOUND", "{path}");
    }
    Ok(())
}

#[tokio::test]
async fn a_list_pages_by_name_and_keeps_its_filters() -> TestResult {
    let f = Fixture::new().await?;
    let (mine, admin) = (app(&f, f.me, &[])?, app(&f, f.other, ADMIN)?);
    let queries = f.path("saved-queries");
    for name in ["b", "a_2", "a", "c"] {
        make(&mine, &queries, name, query("SELECT 1")).await?;
    }
    make(&admin, &queries, "theirs", query("SELECT 2")).await?;
    let names = |page: &Reply| -> Vec<String> {
        page.body["items"]
            .as_array()
            .map(|items| {
                items
                    .iter()
                    .map(|v| v["name"].as_str().unwrap_or_default().to_owned())
                    .collect()
            })
            .unwrap_or_default()
    };
    let first = get(&mine, &format!("{queries}?page_size=3")).await?;
    assert_eq!(names(&first), ["a", "a_2", "b"], "{}", first.body);
    assert!(first.body["items"][0].get("document").is_none());
    let token = first.body["next_page_token"]
        .as_str()
        .ok_or("no next page")?;
    let rest = get(&mine, &format!("{queries}?page_size=3&page_token={token}")).await?;
    assert_eq!(names(&rest), ["c"]);
    assert!(rest.body["next_page_token"].is_null());

    assert_eq!(names(&get(&admin, &queries).await?).len(), 5);
    assert_eq!(
        names(&get(&admin, &format!("{queries}?created_by=me")).await?),
        ["theirs"]
    );
    assert_eq!(
        names(&get(&admin, &format!("{queries}?name=b")).await?),
        ["b"]
    );
    let bad = get(&admin, &format!("{queries}?created_by=you")).await?;
    assert_eq!(bad.status, StatusCode::BAD_REQUEST);
    Ok(())
}

#[tokio::test]
async fn another_persons_object_is_absent_and_a_reader_changes_nothing() -> TestResult {
    let f = Fixture::new().await?;
    let mine = app(&f, f.me, &[])?;
    let queries = f.path("saved-queries");
    let made = make(&mine, &queries, "revenue", query("SELECT 1")).await?;
    let uri = format!("{queries}/{}", made.id());
    let change = || Some(json!({"document": query("SELECT 2")}));
    let restore = format!("{uri}:restore");

    let stranger = app(&f, f.other, &[])?;
    let reader = app(&f, f.other, &["read"])?;
    for (method, path, body) in [
        ("GET", uri.as_str(), None),
        ("PATCH", uri.as_str(), change()),
        ("DELETE", uri.as_str(), None),
        ("POST", restore.as_str(), Some(json!({"number": 1}))),
    ] {
        let absent = send(&stranger, method, path, body.clone(), None).await?;
        assert_eq!(absent.status, StatusCode::NOT_FOUND, "{method} {path}");
        assert_eq!(absent.class(), "KRISHIV_SAVED_QUERY_NOT_FOUND");
        let expected = if method == "GET" {
            StatusCode::OK
        } else {
            StatusCode::FORBIDDEN
        };
        let seen = send(&reader, method, path, body, None).await?;
        assert_eq!(seen.status, expected, "{method} {path}: {}", seen.body);
    }
    for path in ["versions", "versions/1", "diff?from=1"] {
        let absent = get(&stranger, &format!("{uri}/{path}")).await?;
        assert_eq!(absent.status, StatusCode::NOT_FOUND, "{path}");
        assert_eq!(
            get(&reader, &format!("{uri}/{path}")).await?.status,
            StatusCode::OK,
            "{path}"
        );
    }
    let unchanged = get(&mine, &uri).await?;
    assert_eq!(unchanged.body, made.body);
    Ok(())
}

#[tokio::test]
async fn another_workspaces_object_is_absent_to_an_admin_too() -> TestResult {
    let f = Fixture::new().await?;
    let app = app(&f, f.me, ADMIN)?;
    let made = make(&app, &f.path("saved-queries"), "revenue", query("SELECT 1")).await?;
    let there = format!(
        "/api/v1/w/{}/saved-queries",
        WorkspaceId::from_uuid(f.other_ws)
    );
    let uri = format!("{there}/{}", made.id());
    for path in [
        uri.clone(),
        format!("{uri}/versions"),
        format!("{uri}/versions/1"),
    ] {
        assert_eq!(
            get(&app, &path).await?.status,
            StatusCode::NOT_FOUND,
            "{path}"
        );
    }
    let gone = send(&app, "DELETE", &uri, None, None).await?;
    assert_eq!(gone.status, StatusCode::NOT_FOUND);
    assert_eq!(get(&app, &there).await?.body["items"], json!([]));
    // A saved query's id is no dashboard's.
    let crossed = get(&app, &format!("{}/{}", f.path("dashboards"), made.id())).await?;
    assert_eq!(crossed.class(), "KRISHIV_DASHBOARD_NOT_FOUND");
    Ok(())
}

#[tokio::test]
async fn a_hidden_saved_query_reads_as_one_that_is_not_there() -> TestResult {
    let f = Fixture::new().await?;
    let (theirs, mine, admin) = (
        app(&f, f.other, &[])?,
        app(&f, f.me, &[])?,
        app(&f, f.me, ADMIN)?,
    );
    let boards = f.path("dashboards");
    make(
        &theirs,
        &f.path("saved-queries"),
        "salaries",
        query("SELECT 1"),
    )
    .await?;
    let hidden = make(&mine, &boards, "a", board("A", "salaries")).await?;
    let missing = make(&mine, &boards, "a", board("A", "nothing")).await?;
    for reply in [&hidden, &missing] {
        assert_eq!(reply.status, StatusCode::BAD_REQUEST, "{}", reply.body);
        assert_eq!(reply.class(), "KRISHIV_SAVED_QUERY_REFERENCE_NOT_FOUND");
    }
    let text = |r: &Reply| {
        r.body["error"]["message"]
            .as_str()
            .unwrap_or_default()
            .to_owned()
    };
    assert_eq!(text(&hidden).replace("salaries", "nothing"), text(&missing));

    // Of two names refused, the document's first is told, whichever of them is there but hidden.
    for (panel, variable) in [("nothing", "salaries"), ("salaries", "nothing")] {
        let mut both = board("A", panel);
        both["variables"] = json!([{
            "name": "region", "label": "Region", "kind": {"type": "query", "saved_query": variable},
        }]);
        let refused = make(&mine, &boards, "a", both).await?;
        assert_eq!(refused.class(), "KRISHIV_SAVED_QUERY_REFERENCE_NOT_FOUND");
        assert_eq!(text(&refused).replace(panel, "nothing"), text(&missing));
    }

    // Who may read it uses it; its author then still saves the dashboard without that right.
    let made = make(&admin, &boards, "a", board("A", "salaries")).await?;
    assert_eq!(made.status, StatusCode::CREATED, "{}", made.body);
    let uri = format!("{boards}/{}", made.id());
    let kept = json!({"document": board("B", "salaries")});
    assert_eq!(
        send(&mine, "PATCH", &uri, Some(kept), None).await?.status,
        StatusCode::OK
    );
    Ok(())
}

#[tokio::test]
async fn a_bad_body_says_what_is_wrong_and_writes_nothing() -> TestResult {
    let f = Fixture::new().await?;
    let app = app(&f, f.me, &[])?;
    let queries = f.path("saved-queries");
    let long = "x".repeat(501);
    for (body, class) in [
        (
            json!({"name": "Bad Name", "document": query("SELECT 1")}),
            "",
        ),
        (
            json!({"name": "a", "document": query(" ")}),
            "KRISHIV_OBJECT_DOCUMENT_INVALID",
        ),
        (
            json!({"name": "a", "document": query("SELECT 1"), "note": long}),
            "",
        ),
        (
            json!({"name": "a", "document": query("SELECT 1"), "run_as": "x"}),
            "",
        ),
        (json!(["a", query("SELECT 1")]), ""),
        // U+0000 is JSON that Postgres cannot store.
        (
            json!({"name": "a", "document": query("SELECT '\0'")}),
            "KRISHIV_OBJECT_DOCUMENT_INVALID",
        ),
        (
            json!({"name": "a", "document": query("SELECT 1"), "note": "a\0b"}),
            "",
        ),
    ] {
        let refused = send(&app, "POST", &queries, Some(body.clone()), None).await?;
        assert_eq!(refused.status, StatusCode::BAD_REQUEST, "{body}");
        assert_eq!(refused.class(), class, "{body}");
    }
    assert_eq!(get(&app, &queries).await?.body["items"], json!([]));
    let odd = get(&app, &format!("{queries}?name=%00")).await?;
    assert_eq!(odd.status, StatusCode::BAD_REQUEST, "{}", odd.body);

    // What is wrong with the request itself is said before a saved query is looked for.
    let boards = f.path("dashboards");
    let unnamed = make(&app, &boards, "Bad Name", board("A", "nothing")).await?;
    assert_eq!(unnamed.status, StatusCode::BAD_REQUEST);
    assert_eq!(unnamed.class(), "", "{}", unnamed.body);

    // A body that does not read is not quoted back.
    let secret =
        json!({"name": "a", "document": {"version": 1, "title": "T", "sql": 1, "hunter2": 1}});
    let unread = send(&app, "POST", &queries, Some(secret), None).await?;
    assert_eq!(unread.status, StatusCode::BAD_REQUEST);
    assert!(
        !unread.body.to_string().contains("hunter2"),
        "{}",
        unread.body
    );
    Ok(())
}

/// Returns once Postgres itself reports a backend that waits for `holder`'s locks; an error after ten seconds.
async fn waits_for(db: &TestDb, holder: i32) -> TestResult {
    let mut admin = db.connect_admin().await?;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while tokio::time::Instant::now() < deadline {
        let blocked: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM pg_stat_activity WHERE $1 = ANY (pg_blocking_pids(pid))",
        )
        .bind(holder)
        .fetch_one(&mut admin)
        .await?;
        if blocked > 0 {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    Err("nothing waited for the row".into())
}

/// The exemption for a saved query the caller cannot read is of the document the save replaces, not of one read
/// before another person's save was done.
#[tokio::test]
async fn a_save_that_waited_does_not_bring_back_a_hidden_saved_query() -> TestResult {
    let f = Fixture::new().await?;
    let (theirs, mine, admin) = (
        app(&f, f.other, &[])?,
        app(&f, f.me, &[])?,
        app(&f, f.me, ADMIN)?,
    );
    let queries = f.path("saved-queries");
    make(&theirs, &queries, "salaries", query("SELECT 1")).await?;
    let boards = f.path("dashboards");
    let made = make(&admin, &boards, "a", board("A", "salaries")).await?;
    assert_eq!(made.status, StatusCode::CREATED, "{}", made.body);
    let uri = format!("{boards}/{}", made.id());

    // Another save holds the row and takes the saved query off the dashboard.
    let mut tx = f.db.store.workspace(f.org, f.ws).await?;
    let holder: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *tx)
        .await?;
    sqlx::query(
        "UPDATE dashboards SET document = jsonb_set(document, '{panels}', '[]'), version = version + 1 \
         WHERE org_id = $1 AND workspace_id = $2",
    )
    .bind(f.org)
    .bind(f.ws)
    .execute(&mut *tx)
    .await?;
    let body = json!({"document": board("B", "salaries")});
    let save = send(&mine, "PATCH", &uri, Some(body), None);
    tokio::pin!(save);
    tokio::select! {
        done = &mut save => return Err(format!("the save did not wait: {}", done?.status).into()),
        waits = waits_for(&f.db, holder) => waits?,
    }
    tx.commit().await?;
    let refused = save.await?;
    assert_eq!(refused.status, StatusCode::BAD_REQUEST, "{}", refused.body);
    assert_eq!(refused.class(), "KRISHIV_SAVED_QUERY_REFERENCE_NOT_FOUND");
    Ok(())
}

#[tokio::test]
async fn a_document_of_a_later_release_is_listed_and_deleted() -> TestResult {
    let f = Fixture::new().await?;
    let app = app(&f, f.me, &[])?;
    let queries = f.path("saved-queries");
    let made = make(&app, &queries, "later", query("SELECT 1")).await?;
    let uri = format!("{queries}/{}", made.id());
    let mut tx = f.db.store.workspace(f.org, f.ws).await?;
    sqlx::query(
        "UPDATE saved_queries SET document = document || '{\"later\": 1}' \
         WHERE org_id = $1 AND workspace_id = $2",
    )
    .bind(f.org)
    .bind(f.ws)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;

    assert_eq!(
        get(&app, &uri).await?.status,
        StatusCode::INTERNAL_SERVER_ERROR
    );
    let listed = get(&app, &queries).await?;
    assert_eq!(listed.body["items"][0]["name"], "later");
    let versions = get(&app, &format!("{uri}/versions")).await?;
    assert_eq!(versions.status, StatusCode::OK, "{}", versions.body);
    let gone = send(&app, "DELETE", &uri, None, Some("\"1\"")).await?;
    assert_eq!(gone.status, StatusCode::NO_CONTENT, "{}", gone.body);
    Ok(())
}

/// The audit records of the workspace, oldest first: action, outcome, reason and the object's kind, id and name.
async fn records(f: &Fixture) -> Result<Vec<[String; 6]>, Box<dyn Error>> {
    let mut admin = sqlx::PgConnection::connect_with(&f.db.admin_options()).await?;
    let rows: Vec<(String, String, String, String, String, String)> = sqlx::query_as(
        "SELECT action, outcome, coalesce(reason_class, ''), coalesce(object_kind, ''), \
         coalesce(object_id, ''), coalesce(object_name, '') \
         FROM audit_records WHERE org_id = $1 AND workspace_id = $2 ORDER BY insert_order",
    )
    .bind(f.org)
    .bind(f.ws)
    .fetch_all(&mut admin)
    .await?;
    Ok(rows
        .into_iter()
        .map(|r| [r.0, r.1, r.2, r.3, r.4, r.5])
        .collect())
}

#[tokio::test]
async fn a_record_names_the_object_and_a_failed_change_keeps_only_its_record() -> TestResult {
    let f = Fixture::new().await?;
    let mine = app(&f, f.me, &[])?;
    let queries = f.path("saved-queries");
    let made = make(&mine, &queries, "revenue", query("SELECT 1")).await?;
    assert_eq!(made.status, StatusCode::CREATED, "{}", made.body);
    let id = made.id();
    let uri = format!("{queries}/{id}");

    let twice = make(&mine, &queries, "revenue", query("SELECT 2")).await?;
    assert_eq!(twice.status, StatusCode::CONFLICT, "{}", twice.body);
    let change = Some(json!({"document": query("SELECT 2")}));
    let stale = send(&mine, "PATCH", &uri, change.clone(), Some("\"99\"")).await?;
    assert_eq!(stale.status, StatusCode::PRECONDITION_FAILED);
    assert_eq!(get(&mine, &uri).await?.body, made.body);
    let saved = send(&mine, "PATCH", &uri, change, None).await?;
    assert_eq!(saved.status, StatusCode::OK, "{}", saved.body);
    let gone = send(&mine, "DELETE", &uri, None, None).await?;
    assert_eq!(gone.status, StatusCode::NO_CONTENT);

    let left = records(&f).await?;
    let outline: Vec<_> = left
        .iter()
        .map(|[action, outcome, reason, kind, id, name]| {
            assert_eq!(reason.is_empty(), outcome == "allowed", "{action} {reason}");
            [action, outcome, kind, id, name].map(String::as_str)
        })
        .collect();
    let of = |action, outcome, id| [action, outcome, "saved_query", id, "revenue"];
    assert_eq!(
        outline,
        [
            of("saved_query.create", "allowed", id),
            of("saved_query.create", "failed", ""),
            of("saved_query.update", "failed", id),
            of("saved_query.update", "allowed", id),
            of("saved_query.delete", "allowed", id),
        ]
    );
    Ok(())
}

#[tokio::test]
async fn a_record_of_a_refused_create_leaves_out_a_name_that_is_not_valid() -> TestResult {
    let f = Fixture::new().await?;
    let mine = app(&f, f.me, &[])?;
    // The dashboards read a query that exists, so only the name is wrong.
    let made = make(
        &mine,
        &f.path("saved-queries"),
        "revenue",
        query("SELECT 1"),
    )
    .await?;
    assert_eq!(made.status, StatusCode::CREATED, "{}", made.body);
    let long = "x".repeat(65);
    let names = ["a\u{0}b", long.as_str(), "Bad Name"];
    for (collection, document) in [
        ("saved-queries", query("SELECT 1")),
        ("dashboards", board("A", "revenue")),
    ] {
        for name in names {
            let refused = make(&mine, &f.path(collection), name, document.clone()).await?;
            assert_eq!(refused.status, StatusCode::BAD_REQUEST, "{name:?}");
        }
    }

    let left = records(&f).await?;
    let outline: Vec<_> = left
        .iter()
        .skip(1)
        .map(|[action, outcome, reason, kind, id, name]| {
            assert!(!reason.is_empty(), "{action}");
            [action, outcome, kind, id, name].map(String::as_str)
        })
        .collect();
    let query = ["saved_query.create", "failed", "saved_query", "", ""];
    let board = ["dashboard.create", "failed", "dashboard", "", ""];
    assert_eq!(outline, [query, query, query, board, board, board]);
    Ok(())
}
