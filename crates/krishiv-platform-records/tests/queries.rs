// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The query history API over HTTP on a real Postgres (AU-T3; `KRISHIV_PLATFORM_TEST_DATABASE_URL`): the order of
//! the two phases and a cursor across the flip; each filter; visibility (own queries, a managed compute's, any
//! other absent and `404` by id); the detail (live first, else the newest ended); the refusals (a token with other
//! filters or for a phase the status does not read, an unknown field, a bad filter, no caller).

use std::error::Error;
use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::{Extension, Router};
use krishiv_platform_api::access::{AccessCheck, CheckFuture};
use krishiv_platform_api::openapi::{Surface, document};
use krishiv_platform_api::{ApiRouter, Caller, FrameConfig, Listener, RouteEntry, RouteTable};
use krishiv_platform_records::queries::{FixedManaged, Queries, mount_queries, query_entries};
use krishiv_platform_testkit::TestDb;
use krishiv_platform_types::{
    ComputeId, PersonId, PlatformId, ServicePrincipalId, StatementId, WorkspaceId,
};
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

struct Fixture {
    db: TestDb,
    caller: Caller,
    workspace: Uuid,
}

impl Fixture {
    fn me(&self) -> String {
        PersonId::from_uuid(self.caller.principal_id).to_string()
    }

    fn ws(&self) -> String {
        WorkspaceId::from_uuid(self.workspace).to_string()
    }
}

async fn fixture() -> Result<Fixture, Box<dyn Error>> {
    let db = TestDb::new().await?;
    let caller = Caller {
        org_id: Uuid::new_v4(),
        principal_id: Uuid::new_v4(),
    };
    let workspace = Uuid::new_v4();
    let mut tx = db.store.organization(caller.org_id).await?;
    sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, 'o', 'o')")
        .bind(caller.org_id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO endpoint_labels (region, label) VALUES ('local', 'w')")
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region) \
         VALUES ($1, $2, 'w', 'w', 'w', 'local')",
    )
    .bind(caller.org_id)
    .bind(workspace)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Fixture {
        db,
        caller,
        workspace,
    })
}

/// One seeded query.
#[derive(Clone)]
struct Row {
    compute: &'static str,
    query: &'static str,
    /// `queued`, `running` or `ended` (live); `finished`, `failed`, `cancelled` (history).
    state: &'static str,
    principal: String,
    principal_kind: &'static str,
    actor: Option<(String, &'static str)>,
    /// Minutes before now: `submitted_at` of a live row (`None`: not submitted yet), `ended_at` of a history row.
    minutes_ago: Option<i64>,
    job: bool,
}

impl Row {
    fn new(compute: &'static str, query: &'static str, state: &'static str, by: &str) -> Self {
        Self {
            compute,
            query,
            state,
            principal: by.to_owned(),
            principal_kind: "person",
            actor: None,
            minutes_ago: Some(1),
            job: false,
        }
    }

    fn ago(mut self, minutes: Option<i64>) -> Self {
        self.minutes_ago = minutes;
        self
    }

    fn live(&self) -> bool {
        matches!(self.state, "queued" | "running" | "ended")
    }
}

/// Seeds `rows` in one transaction, so `now()` is one time for all of them (two rows `ago` the same are a tie).
async fn seed(f: &Fixture, rows: &[Row]) -> TestResult {
    let mut admin = f.db.connect_admin().await?;
    let mut tx = sqlx::Connection::begin(&mut admin).await?;
    for row in rows {
        let at = row
            .minutes_ago
            .map(|m| format!("now() - interval '{m} minutes'"))
            .unwrap_or_else(|| "NULL".to_owned());
        let (actor, actor_kind) = match &row.actor {
            Some((id, kind)) => (Some(id.clone()), Some(*kind)),
            None => (None, None),
        };
        let job = row.job.then_some("job_1");
        let sql = if row.live() {
            let ended = if row.state == "ended" {
                "now(), 'engine'"
            } else {
                "NULL, NULL"
            };
            format!(
                "INSERT INTO query_live (org_id, workspace_id, compute_id, session_id, query_id, member_id, state, \
                 principal_id, principal_kind, actor_id, actor_kind, statement_text, submitted_at, ended_at, \
                 ended_by, job_id, seq) \
                 VALUES ($1, $2, $3, 's1', $4, 'm1', $5, $6, $7, $8, $9, 'SELECT 1', {at}, {ended}, $10, 1)"
            )
        } else {
            format!(
                "INSERT INTO query_history (org_id, workspace_id, compute_id, session_id, query_id, ended_at, \
                 member_id, state, principal_id, principal_kind, actor_id, actor_kind, statement_text, \
                 submitted_at, wall_ns, job_id, seq, ended_by) \
                 VALUES ($1, $2, $3, 's1', $4, {at}, 'm1', $5, $6, $7, $8, $9, 'SELECT 1', \
                 {at} - interval '1 second', 1000, $10, 1, 'engine')"
            )
        };
        sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(f.caller.org_id)
            .bind(f.workspace)
            .bind(row.compute)
            .bind(row.query)
            .bind(row.state)
            .bind(&row.principal)
            .bind(row.principal_kind)
            .bind(actor)
            .bind(actor_kind)
            .bind(job)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok(())
}

/// Allows every request: which rows a caller sees is the module's rule, under test here.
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

fn app(f: &Fixture, caller: Option<Caller>, managed: &[&str]) -> Result<Router, Box<dyn Error>> {
    let table = RouteTable::new(query_entries()).map_err(|p| format!("{p:?}"))?;
    let mut router = ApiRouter::new(table, Listener::Public).access(Arc::new(Allow));
    if let Some(c) = caller {
        router = router.authenticate(Extension(c));
    }
    let queries = Queries::new(
        f.db.store.clone(),
        Arc::new(FixedManaged(
            managed.iter().map(|m| (*m).to_owned()).collect(),
        )),
    );
    Ok(mount_queries(router, &queries)?.finish((), FrameConfig::default())?)
}

async fn get(app: &Router, uri: &str) -> Result<(StatusCode, Value), Box<dyn Error>> {
    let request = Request::builder().uri(uri).body(Body::empty())?;
    let response = app.clone().oneshot(request).await?;
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20).await?;
    let value = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes)?
    };
    Ok((status, value))
}

/// The query ids of a list answer, in order.
fn ids(page: &Value) -> Vec<String> {
    page["items"]
        .as_array()
        .map(|items| {
            items
                .iter()
                .map(|i| i["query_id"].as_str().unwrap_or_default().to_owned())
                .collect()
        })
        .unwrap_or_default()
}

/// Every page of `uri` (which has a `?`), `size` at a time: the ids and the number of pages.
async fn all(app: &Router, uri: &str, size: u32) -> Result<(Vec<String>, usize), Box<dyn Error>> {
    let mut seen = Vec::new();
    let mut token: Option<String> = None;
    let mut pages = 0;
    loop {
        let page_uri = match &token {
            Some(t) => format!("{uri}&page_size={size}&page_token={t}"),
            None => format!("{uri}&page_size={size}"),
        };
        let (status, page) = get(app, &page_uri).await?;
        assert_eq!(status, StatusCode::OK, "{page_uri}: {page}");
        seen.extend(ids(&page));
        pages += 1;
        match page["next_page_token"].as_str() {
            Some(next) => token = Some(next.to_owned()),
            None => break,
        }
        assert!(pages < 20, "{uri}: the list does not end");
    }
    Ok((seen, pages))
}

#[tokio::test]
async fn live_rows_come_first_then_history_and_a_cursor_crosses_the_flip() -> TestResult {
    let f = fixture().await?;
    let me = f.me();
    seed(
        &f,
        &[
            Row::new("cmp_a", "q_run_old", "running", &me).ago(Some(30)),
            Row::new("cmp_a", "q_queued_new", "queued", &me).ago(Some(2)),
            // The same submit time on two computes: the query key decides, descending.
            Row::new("cmp_b", "q_run_tie_b", "running", &me).ago(Some(10)),
            Row::new("cmp_a", "q_run_tie_a", "running", &me).ago(Some(10)),
            // Two rows not submitted yet: a page boundary between them takes the `(at IS NULL AND key < k)` branch.
            Row::new("cmp_b", "q_unsubmitted_b", "queued", &me).ago(None),
            Row::new("cmp_a", "q_unsubmitted", "running", &me).ago(None),
            // Ended in query_live: only the history row shows it.
            Row::new("cmp_a", "q_ended_live", "ended", &me).ago(Some(1)),
            Row::new("cmp_a", "q_fin_new", "finished", &me).ago(Some(5)),
            Row::new("cmp_a", "q_fail_mid", "failed", &me).ago(Some(60)),
            Row::new("cmp_a", "q_cancel_old", "cancelled", &me).ago(Some(600)),
        ],
    )
    .await?;
    let app = app(&f, Some(f.caller), &[])?;
    let expected = [
        "q_queued_new",
        "q_run_tie_b",
        "q_run_tie_a",
        "q_run_old",
        "q_unsubmitted_b",
        "q_unsubmitted",
        "q_fin_new",
        "q_fail_mid",
        "q_cancel_old",
    ];
    let uri = format!("/api/v1/w/{}/queries?", f.ws());
    for size in [1, 2, 3, 5, 8, 50] {
        let (seen, pages) = all(&app, &uri, size).await?;
        assert_eq!(seen, expected, "page size {size}");
        let size = usize::try_from(size)?;
        assert_eq!(pages, expected.len().div_ceil(size), "page size {size}");
    }
    let (_, first) = get(&app, &format!("{uri}page_size=50")).await?;
    let items = first["items"].as_array().cloned().unwrap_or_default();
    assert_eq!(items[0]["phase"], "live");
    assert_eq!(items[0]["state"], "queued");
    assert!(items[0].get("ended_at").is_none(), "{}", items[0]);
    assert!(
        items[0]["submitted_at"]
            .as_str()
            .is_some_and(|t| t.ends_with('Z'))
    );
    assert_eq!(items[6]["phase"], "history");
    assert_eq!(items[6]["state"], "finished");
    assert_eq!(items[6]["wall_ns"], 1000);
    assert_eq!(items[6]["principal_id"], me.as_str());
    assert_eq!(items[6]["source"], "other");
    Ok(())
}

#[tokio::test]
async fn each_filter_narrows_the_list() -> TestResult {
    let f = fixture().await?;
    let me = f.me();
    let robot = ServicePrincipalId::from_uuid(f.caller.principal_id).to_string();
    let other = PersonId::from_uuid(Uuid::new_v4()).to_string();
    let mut agent_run = Row::new("cmp_a", "q_agent", "finished", "agt_1").ago(Some(3));
    agent_run.principal_kind = "agent";
    agent_run.actor = Some((me.clone(), "service"));
    let mut job_run = Row::new("cmp_b", "q_job", "failed", &me).ago(Some(4));
    job_run.job = true;
    seed(
        &f,
        &[
            Row::new("cmp_a", "q_running", "running", &me).ago(Some(1)),
            Row::new("cmp_b", "q_queued", "queued", &robot).ago(Some(2)),
            agent_run,
            job_run,
            Row::new("cmp_b", "q_old", "cancelled", &me).ago(Some(180)),
            // Another person's on an unmanaged compute: never listed.
            Row::new("cmp_a", "q_other", "finished", &other).ago(Some(1)),
        ],
    )
    .await?;
    let app = app(&f, Some(f.caller), &[])?;
    let ws = f.ws();
    let list = |query: String| {
        let app = app.clone();
        let ws = ws.clone();
        async move {
            let (status, page) = get(&app, &format!("/api/v1/w/{ws}/queries?{query}")).await?;
            assert_eq!(status, StatusCode::OK, "{query}: {page}");
            Ok::<_, Box<dyn Error>>(ids(&page))
        }
    };
    assert_eq!(
        list(String::new()).await?,
        ["q_running", "q_queued", "q_agent", "q_job", "q_old"]
    );
    assert_eq!(list("status=running".into()).await?, ["q_running"]);
    assert_eq!(list("status=queued".into()).await?, ["q_queued"]);
    assert_eq!(list("status=failed".into()).await?, ["q_job"]);
    assert_eq!(
        list("compute=cmp_b".into()).await?,
        ["q_queued", "q_job", "q_old"]
    );
    assert_eq!(list(format!("person={robot}")).await?, ["q_queued"]);
    // The actor counts as the person.
    assert_eq!(
        list(format!("person={me}")).await?,
        ["q_running", "q_agent", "q_job", "q_old"]
    );
    assert_eq!(list(format!("person={other}")).await?, Vec::<String>::new());
    assert_eq!(list("source=job_run".into()).await?, ["q_job"]);
    assert_eq!(list("source=agent".into()).await?, ["q_agent"]);
    assert_eq!(
        list("source=other".into()).await?,
        ["q_running", "q_queued", "q_old"]
    );
    let hour_ago = (jiff::Timestamp::now() - jiff::SignedDuration::from_hours(1)).to_string();
    let minute_ago = (jiff::Timestamp::now() - jiff::SignedDuration::from_secs(150)).to_string();
    assert_eq!(
        list(format!("from={hour_ago}")).await?,
        ["q_running", "q_queued", "q_agent", "q_job"]
    );
    assert_eq!(list(format!("to={hour_ago}")).await?, ["q_old"]);
    assert_eq!(
        list(format!("from={hour_ago}&to={minute_ago}")).await?,
        ["q_agent", "q_job"]
    );
    assert_eq!(
        list(format!(
            "compute=cmp_b&status=failed&source=job_run&person={me}"
        ))
        .await?,
        ["q_job"]
    );
    Ok(())
}

/// The console's Source words (J6-D): a history row's `tags.source` names its client when it is one of the
/// console's; any other tag, and a live row (no tags), is `other`; a job run and an agent win over a tag.
#[tokio::test]
async fn a_history_rows_tags_source_names_its_client() -> TestResult {
    let f = fixture().await?;
    let me = f.me();
    let mut job_run = Row::new("cmp_a", "q_job", "finished", &me).ago(Some(5));
    job_run.job = true;
    seed(
        &f,
        &[
            Row::new("cmp_a", "q_live", "running", &me).ago(Some(1)),
            Row::new("cmp_a", "q_editor", "finished", &me).ago(Some(2)),
            Row::new("cmp_a", "q_notebook", "failed", &me).ago(Some(3)),
            Row::new("cmp_a", "q_fax", "finished", &me).ago(Some(4)),
            job_run,
        ],
    )
    .await?;
    let mut admin = f.db.connect_admin().await?;
    for (query, source) in [
        ("q_editor", "sql_editor"),
        ("q_notebook", "notebook"),
        ("q_fax", "fax"),
        ("q_job", "sql_editor"),
    ] {
        sqlx::query("UPDATE query_history SET tags = jsonb_build_object('source', $2::text) WHERE query_id = $1")
            .bind(query)
            .bind(source)
            .execute(&mut admin)
            .await?;
    }
    let app = app(&f, Some(f.caller), &[])?;
    let ws = f.ws();
    let (status, page) = get(&app, &format!("/api/v1/w/{ws}/queries")).await?;
    assert_eq!(status, StatusCode::OK, "{page}");
    let sources: Vec<(String, String)> = page["items"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .iter()
        .map(|i| {
            (
                i["query_id"].as_str().unwrap_or_default().to_owned(),
                i["source"].as_str().unwrap_or_default().to_owned(),
            )
        })
        .collect();
    let want = [
        ("q_live", "other"),
        ("q_editor", "sql_editor"),
        ("q_notebook", "notebook"),
        ("q_fax", "other"),
        ("q_job", "job_run"),
    ];
    assert_eq!(
        sources,
        want.map(|(q, s)| (q.to_owned(), s.to_owned())),
        "{page}"
    );
    for (filter, expected) in [
        ("sql_editor", vec!["q_editor"]),
        ("notebook", vec!["q_notebook"]),
        ("other", vec!["q_live", "q_fax"]),
        ("job_run", vec!["q_job"]),
        ("bi_tool", vec![]),
    ] {
        let (status, page) = get(&app, &format!("/api/v1/w/{ws}/queries?source={filter}")).await?;
        assert_eq!(status, StatusCode::OK, "{filter}: {page}");
        assert_eq!(ids(&page), expected, "{filter}");
    }
    let (status, _) = get(&app, &format!("/api/v1/w/{ws}/queries?source=interactive")).await?;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    Ok(())
}

/// A history row's `query_tag` is the tag of that key, else the one a Spark Connect client's `addTag` string names;
/// one that breaks the rule for a tag, and a plain tag of the key alone, is none.
#[tokio::test]
async fn a_history_rows_query_tag_is_read_from_its_tags() -> TestResult {
    let f = fixture().await?;
    let me = f.me();
    let rows = [
        (
            "q_key",
            json!({"query_tag": "nightly", "query_tag=other": ""}),
            Some("nightly"),
        ),
        (
            "q_string",
            json!({"query_tag=b": "", "query_tag=a=1": ""}),
            Some("a=1"),
        ),
        ("q_value", json!({"query_tag=a": "set"}), None),
        ("q_plain", json!({"query_tag": ""}), None),
        ("q_long", json!({"query_tag": "x".repeat(129)}), None),
        ("q_none", json!({"source": "sql_editor"}), None),
    ];
    let seeded: Vec<Row> = rows
        .iter()
        .enumerate()
        .map(|(i, (id, ..))| Row::new("cmp_a", id, "finished", &me).ago(i64::try_from(i + 1).ok()))
        .collect();
    seed(&f, &seeded).await?;
    let mut admin = f.db.connect_admin().await?;
    for (id, tags, _) in &rows {
        sqlx::query("UPDATE query_history SET tags = $2::text::jsonb WHERE query_id = $1")
            .bind(id)
            .bind(tags.to_string())
            .execute(&mut admin)
            .await?;
    }
    let app = app(&f, Some(f.caller), &[])?;
    let (status, page) = get(&app, &format!("/api/v1/w/{}/queries", f.ws())).await?;
    assert_eq!(status, StatusCode::OK, "{page}");
    let read: Vec<(Option<&str>, Option<&str>)> = page["items"]
        .as_array()
        .ok_or("no items")?
        .iter()
        .map(|q| (q["query_id"].as_str(), q["query_tag"].as_str()))
        .collect();
    assert_eq!(read, rows.each_ref().map(|(id, _, tag)| (Some(*id), *tag)));
    Ok(())
}

#[tokio::test]
async fn a_caller_sees_their_own_queries_and_a_managed_computes_and_no_other() -> TestResult {
    let f = fixture().await?;
    let me = f.me();
    let other = PersonId::from_uuid(Uuid::new_v4()).to_string();
    seed(
        &f,
        &[
            Row::new("cmp_a", "q_mine", "running", &me).ago(Some(1)),
            Row::new("cmp_a", "q_theirs_a", "running", &other).ago(Some(2)),
            Row::new("cmp_b", "q_theirs_b", "finished", &other).ago(Some(3)),
        ],
    )
    .await?;
    let ws = f.ws();
    let plain = app(&f, Some(f.caller), &[])?;
    let (_, page) = get(&plain, &format!("/api/v1/w/{ws}/queries")).await?;
    assert_eq!(ids(&page), ["q_mine"]);
    let (status, _) = get(&plain, &format!("/api/v1/w/{ws}/queries/q_theirs_a")).await?;
    assert_eq!(status, StatusCode::NOT_FOUND, "hidden means absent");
    let manager = app(&f, Some(f.caller), &["cmp_b"])?;
    let (_, page) = get(&manager, &format!("/api/v1/w/{ws}/queries")).await?;
    assert_eq!(ids(&page), ["q_mine", "q_theirs_b"]);
    let (status, record) = get(&manager, &format!("/api/v1/w/{ws}/queries/q_theirs_b")).await?;
    assert_eq!(status, StatusCode::OK, "{record}");
    assert_eq!(record["compute_id"], "cmp_b");
    // Another organization's caller in this workspace sees nothing: the store's row security.
    let stranger = Caller {
        org_id: Uuid::new_v4(),
        principal_id: f.caller.principal_id,
    };
    let foreign = app(&f, Some(stranger), &["cmp_a", "cmp_b"])?;
    let (status, page) = get(&foreign, &format!("/api/v1/w/{ws}/queries")).await?;
    assert!(
        status != StatusCode::OK || ids(&page).is_empty(),
        "{status}: {page}"
    );
    Ok(())
}

#[tokio::test]
async fn a_reported_statement_is_shown_to_those_who_manage_its_compute() -> TestResult {
    let f = fixture().await?;
    let me = f.me();
    seed(
        &f,
        &[
            Row::new("cmp_a", "q_ours", "running", &me).ago(Some(1)),
            Row::new("cmp_b", "q_told", "running", &me).ago(Some(2)),
            Row::new("cmp_b", "q_told_ended", "finished", &me).ago(Some(3)),
        ],
    )
    .await?;
    let mut admin = f.db.connect_admin().await?;
    for table in ["query_live", "query_history"] {
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "UPDATE {table} SET reported_by = 'compute' WHERE compute_id = 'cmp_b'"
        )))
        .execute(&mut admin)
        .await?;
    }
    let list = format!("/api/v1/w/{}/queries", f.ws());
    for (managed, hidden) in [(&[][..], true), (&["cmp_b"][..], false)] {
        let app = app(&f, Some(f.caller), managed)?;
        let (_, page) = get(&app, &list).await?;
        assert_eq!(ids(&page), ["q_ours", "q_told", "q_told_ended"]);
        let items = page["items"].as_array().ok_or("items")?;
        for item in items {
            let told = item["compute_id"] == "cmp_b";
            assert_eq!(
                item["reported_by"],
                if told { "compute" } else { "platform" }
            );
            assert_eq!(item["statement_hidden"], told && hidden, "{item}");
            assert_eq!(item["statement_text"].is_null(), told && hidden, "{item}");
        }
        for query in ["q_told", "q_told_ended"] {
            let (status, record) = get(&app, &format!("{list}/{query}")).await?;
            assert_eq!(status, StatusCode::OK, "{record}");
            assert_eq!(record["statement_hidden"], hidden, "{record}");
            assert_eq!(record["statement_text"].is_null(), hidden, "{record}");
        }
        let (_, page) = get(&app, &format!("{list}?reported_by=compute")).await?;
        assert_eq!(ids(&page), ["q_told", "q_told_ended"]);
        let (_, page) = get(&app, &format!("{list}?reported_by=platform")).await?;
        assert_eq!(ids(&page), ["q_ours"]);
        let (status, _) = get(&app, &format!("{list}?reported_by=engine")).await?;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }
    Ok(())
}

#[tokio::test]
async fn the_detail_is_the_live_row_else_the_newest_ended_one() -> TestResult {
    let f = fixture().await?;
    let me = f.me();
    seed(
        &f,
        &[
            // One engine id on two computes ended twice, and running again on a third.
            Row::new("cmp_a", "q_1", "finished", &me).ago(Some(90)),
            Row::new("cmp_b", "q_1", "failed", &me).ago(Some(30)),
            Row::new("cmp_a", "q_2", "finished", &me).ago(Some(90)),
            Row::new("cmp_b", "q_2", "failed", &me).ago(Some(30)),
            Row::new("cmp_c", "q_2", "running", &me).ago(Some(5)),
            Row::new("cmp_c", "q_3", "ended", &me).ago(Some(5)),
        ],
    )
    .await?;
    let app = app(&f, Some(f.caller), &[])?;
    let ws = f.ws();
    let (status, one) = get(&app, &format!("/api/v1/w/{ws}/queries/q_1")).await?;
    assert_eq!(status, StatusCode::OK, "{one}");
    assert_eq!(
        (one["phase"].clone(), one["compute_id"].clone()),
        ("history".into(), "cmp_b".into())
    );
    let (_, two) = get(&app, &format!("/api/v1/w/{ws}/queries/q_2")).await?;
    assert_eq!(
        (two["phase"].clone(), two["state"].clone()),
        ("live".into(), "running".into())
    );
    // Ended in query_live with no history row yet: not found.
    let (status, _) = get(&app, &format!("/api/v1/w/{ws}/queries/q_3")).await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = get(&app, &format!("/api/v1/w/{ws}/queries/q_none")).await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    // The rest of the key narrows it: the older end on cmp_a, the live one only in its own session.
    let (status, older) = get(&app, &format!("/api/v1/w/{ws}/queries/q_1?compute=cmp_a")).await?;
    assert_eq!(status, StatusCode::OK, "{older}");
    assert_eq!(
        (older["phase"].clone(), older["compute_id"].clone()),
        ("history".into(), "cmp_a".into())
    );
    let (status, live) = get(
        &app,
        &format!("/api/v1/w/{ws}/queries/q_2?compute=cmp_c&session=s1"),
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{live}");
    assert_eq!(live["state"], "running");
    let (status, _) = get(&app, &format!("/api/v1/w/{ws}/queries/q_2?session=s2")).await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    for bad in ["compute=", "session=", "query=q_2"] {
        let (status, body) = get(&app, &format!("/api/v1/w/{ws}/queries/q_2?{bad}")).await?;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}: {body}");
    }
    Ok(())
}

/// A failed query's message can quote the data it read: only the principal who ran it gets it, and only in the
/// single-query read. Rights over the compute show another principal the class, never the message.
#[tokio::test]
async fn only_the_principal_who_ran_a_failed_query_reads_its_message() -> TestResult {
    let f = fixture().await?;
    let me = f.me();
    let other = PersonId::from_uuid(Uuid::new_v4());
    seed(
        &f,
        &[
            Row::new("cmp_a", "q_mine", "failed", &me),
            Row::new("cmp_a", "q_done", "finished", &me),
        ],
    )
    .await?;
    let mut admin = f.db.connect_admin().await?;
    for query in ["q_mine", "q_done"] {
        sqlx::query(
            "INSERT INTO query_errors (org_id, workspace_id, compute_id, session_id, query_id, owner_principal, \
             error_sqlstate, error_message) VALUES ($1, $2, 'cmp_a', 's1', $3, $4, '22012', 'Division by zero.')",
        )
        .bind(f.caller.org_id)
        .bind(f.workspace)
        .bind(query)
        .bind(f.caller.principal_id)
        .execute(&mut admin)
        .await?;
    }
    let ws = f.ws();
    let mine = app(&f, Some(f.caller), &[])?;
    let (status, record) = get(&mine, &format!("/api/v1/w/{ws}/queries/q_mine")).await?;
    assert_eq!(status, StatusCode::OK, "{record}");
    assert_eq!(record["error_message"], "Division by zero.", "{record}");
    assert_eq!(record["error_sqlstate"], "22012", "{record}");
    let (_, page) = get(&mine, &format!("/api/v1/w/{ws}/queries")).await?;
    assert!(!page.to_string().contains("Division by zero."), "{page}");
    let (_, record) = get(&mine, &format!("/api/v1/w/{ws}/queries/q_done")).await?;
    assert_eq!(record.get("error_message"), None, "{record}");
    let manager = Caller {
        org_id: f.caller.org_id,
        principal_id: other.as_uuid(),
    };
    let theirs = app(&f, Some(manager), &["cmp_a"])?;
    let (status, record) = get(&theirs, &format!("/api/v1/w/{ws}/queries/q_mine")).await?;
    assert_eq!(status, StatusCode::OK, "{record}");
    assert_eq!(record.get("error_message"), None, "{record}");
    assert_eq!(record.get("error_sqlstate"), None, "{record}");
    Ok(())
}

/// A row that the platform wrote before the submit has no member until the engine's first event, and none at all when
/// no event comes. `/api/v1` (v0.1.0) promises `member_id` on every query, so both phases leave such a row out, in the
/// list and by id (404), and show it once a member is known.
#[tokio::test]
async fn a_query_without_a_member_is_left_out_until_one_is_known() -> TestResult {
    let f = fixture().await?;
    let me = f.me();
    seed(
        &f,
        &[
            Row::new("cmp_a", "q_live", "queued", &me).ago(Some(5)),
            Row::new("cmp_a", "q_old", "failed", &me).ago(Some(30)),
            Row::new("cmp_a", "q_known", "failed", &me).ago(Some(40)),
        ],
    )
    .await?;
    let mut admin = f.db.connect_admin().await?;
    for table in ["query_live", "query_history"] {
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "UPDATE {table} SET member_id = NULL WHERE query_id <> 'q_known'"
        )))
        .execute(&mut admin)
        .await?;
    }
    let app = app(&f, Some(f.caller), &[])?;
    let ws = f.ws();
    let (status, page) = get(&app, &format!("/api/v1/w/{ws}/queries")).await?;
    assert_eq!(status, StatusCode::OK, "{page}");
    assert_eq!(ids(&page), ["q_known"]);
    assert_eq!(page["items"][0]["member_id"], "m1", "{page}");
    for id in ["q_live", "q_old"] {
        let (status, one) = get(&app, &format!("/api/v1/w/{ws}/queries/{id}")).await?;
        assert_eq!(status, StatusCode::NOT_FOUND, "{one}");
    }
    sqlx::query("UPDATE query_live SET member_id = 'm2' WHERE query_id = 'q_live'")
        .execute(&mut admin)
        .await?;
    let (status, one) = get(&app, &format!("/api/v1/w/{ws}/queries/q_live")).await?;
    assert_eq!(status, StatusCode::OK, "{one}");
    assert_eq!(one["member_id"], "m2", "{one}");
    let (_, page) = get(&app, &format!("/api/v1/w/{ws}/queries")).await?;
    assert_eq!(ids(&page), ["q_live", "q_known"]);
    Ok(())
}

/// J6-D ((e)): a query a console or MCP statement ran names that statement, by the key the statement sent
/// (compute, session, operation id), and its live source is the statement's origin; a query the statement routes
/// did not send names none and is `other`, and so is one whose key differs only in its session.
#[tokio::test]
async fn a_query_names_the_statement_that_ran_it() -> TestResult {
    let f = fixture().await?;
    let me = f.me();
    let (compute, session, operation, statement) = (
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
    );
    let (mcp_operation, mcp_statement) = (Uuid::new_v4(), Uuid::new_v4());
    let mut admin = f.db.connect_admin().await?;
    sqlx::query(
        "INSERT INTO computes (org_id, workspace_id, id, name, name_key, endpoint_label, kind, size, profile, \
         backend, spark_version, owner_principal, created_by) \
         VALUES ($1, $2, $3, 'etl', 'etl', 'abcdefghijklmnopqrstuvwxyz', 'shared', 'small', 'sql', 'local', '4.1', \
         $4, $4)",
    )
    .bind(f.caller.org_id)
    .bind(f.workspace)
    .bind(compute)
    .bind(f.caller.principal_id)
    .execute(&mut admin)
    .await?;
    sqlx::query(
        "INSERT INTO console_statements (org_id, workspace_id, id, owner_principal, origin, compute_id, session_id, \
         operation_id, idempotency_key, request_hash, state, error_class, created_at, finished_at, expires_at, \
         query_tag) \
         VALUES ($1, $2, $3, $4, 'console', $5, $6, $7, 'k', decode(repeat('00', 32), 'hex'), 'failed', \
         'DIVIDE_BY_ZERO', now(), now(), now() + interval '1 hour', 'nightly')",
    )
    .bind(f.caller.org_id)
    .bind(f.workspace)
    .bind(statement)
    .bind(f.caller.principal_id)
    .bind(compute)
    .bind(session)
    .bind(operation)
    .execute(&mut admin)
    .await?;
    sqlx::query(
        "INSERT INTO console_statements (org_id, workspace_id, id, owner_principal, origin, jti, compute_id, \
         session_id, operation_id, idempotency_key, request_hash, state, created_at, expires_at) \
         VALUES ($1, $2, $3, $4, 'mcp', 'j', $5, $6, $7, 'k', decode(repeat('00', 32), 'hex'), 'pending', now(), \
         now() + interval '1 hour')",
    )
    .bind(f.caller.org_id)
    .bind(f.workspace)
    .bind(mcp_statement)
    .bind(f.caller.principal_id)
    .bind(compute)
    .bind(session)
    .bind(mcp_operation)
    .execute(&mut admin)
    .await?;
    for (session, query) in [
        (session.to_string(), mcp_operation.to_string()),
        (session.to_string(), operation.to_string()),
        (Uuid::new_v4().to_string(), operation.to_string()),
        (session.to_string(), Uuid::new_v4().to_string()),
    ] {
        sqlx::query(
            "INSERT INTO query_live (org_id, workspace_id, compute_id, session_id, query_id, member_id, state, \
             principal_id, principal_kind, submitted_at, seq) \
             VALUES ($1, $2, $3, $4, $5, 'm1', 'running', $6, 'person', now(), 1)",
        )
        .bind(f.caller.org_id)
        .bind(f.workspace)
        .bind(compute.to_string())
        .bind(session)
        .bind(query)
        .bind(&me)
        .execute(&mut admin)
        .await?;
    }
    let app = app(&f, Some(f.caller), &[])?;
    let ws = f.ws();
    let (status, page) = get(&app, &format!("/api/v1/w/{ws}/queries")).await?;
    assert_eq!(status, StatusCode::OK, "{page}");
    let mut named: Vec<(String, Value, Value)> = page["items"]
        .as_array()
        .ok_or("no items")?
        .iter()
        .map(|q| {
            (
                format!(
                    "{}/{}",
                    q["session_id"].as_str().unwrap_or(""),
                    q["query_id"].as_str().unwrap_or("")
                ),
                q["statement_id"].clone(),
                q["source"].clone(),
            )
        })
        .collect();
    named.sort_by_key(|(_, id, _)| id.is_null());
    let tagged: Vec<(&Value, &Value)> = page["items"]
        .as_array()
        .ok_or("no items")?
        .iter()
        .filter(|q| q.get("query_tag").is_some())
        .map(|q| (&q["statement_id"], &q["query_tag"]))
        .collect();
    assert_eq!(
        tagged,
        [(
            &Value::from(StatementId::from_uuid(statement).to_string()),
            &Value::from("nightly")
        )],
        "a live row has its statement's tag: {page}"
    );
    let want = StatementId::from_uuid(statement).to_string();
    let want_mcp = StatementId::from_uuid(mcp_statement).to_string();
    // a live row has no tags, so its source is its statement's origin.
    let (with, without) = named.split_at(2);
    let mut with = with.to_vec();
    with.sort_by(|x, y| x.0.cmp(&y.0));
    let mut want_with = vec![
        (
            format!("{session}/{operation}"),
            Value::from(want.clone()),
            Value::from("sql_editor"),
        ),
        (
            format!("{session}/{mcp_operation}"),
            Value::from(want_mcp),
            Value::from("agent"),
        ),
    ];
    want_with.sort_by(|x, y| x.0.cmp(&y.0));
    assert_eq!(with, want_with);
    assert_eq!(without.len(), 2, "{page}");
    assert!(
        without
            .iter()
            .all(|(_, id, source)| id.is_null() && source == "other"),
        "{page}"
    );
    for (source, count) in [("sql_editor", 1), ("agent", 1), ("other", 2)] {
        let (status, page) = get(&app, &format!("/api/v1/w/{ws}/queries?source={source}")).await?;
        assert_eq!(status, StatusCode::OK, "{page}");
        assert_eq!(
            page["items"].as_array().ok_or("no items")?.len(),
            count,
            "{source}: {page}"
        );
    }
    let (status, one) = get(
        &app,
        &format!("/api/v1/w/{ws}/queries/{operation}?compute={compute}&session={session}"),
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{one}");
    assert_eq!(one["statement_id"], want.as_str());
    // The id the computes list gives names the same compute as the UUID its records hold.
    let public = ComputeId::from_uuid(compute);
    let (status, same) = get(
        &app,
        &format!("/api/v1/w/{ws}/queries/{operation}?compute={public}&session={session}"),
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{same}");
    assert_eq!(same["statement_id"], want.as_str());
    let mut listed = Vec::new();
    for id in [compute.to_string(), public.to_string()] {
        let (status, page) = get(&app, &format!("/api/v1/w/{ws}/queries?compute={id}")).await?;
        assert_eq!(status, StatusCode::OK, "{page}");
        assert_ne!(page["items"], json!([]), "{id}: {page}");
        listed.push(page["items"].clone());
    }
    assert_eq!(listed[0], listed[1]);
    Ok(())
}

#[tokio::test]
async fn refusals() -> TestResult {
    let f = fixture().await?;
    let me = f.me();
    seed(
        &f,
        &[
            Row::new("cmp_a", "q_a", "running", &me).ago(Some(1)),
            Row::new("cmp_a", "q_b", "running", &me).ago(Some(2)),
            Row::new("cmp_a", "q_c", "finished", &me).ago(Some(3)),
            Row::new("cmp_a", "q_d", "finished", &me).ago(Some(4)),
        ],
    )
    .await?;
    let app = app(&f, Some(f.caller), &[])?;
    let ws = f.ws();
    let base = format!("/api/v1/w/{ws}/queries");
    // A history-phase token: the third item is the first ended one.
    let (_, page) = get(&app, &format!("{base}?page_size=3")).await?;
    let history_token = page["next_page_token"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    let (_, page) = get(&app, &format!("{base}?page_size=1&status=running")).await?;
    let running_token = page["next_page_token"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    for (uri, field) in [
        (
            format!("{base}?page_size=3&compute=cmp_a&page_token={history_token}"),
            "page_token",
        ),
        (
            format!("{base}?page_size=1&page_token={running_token}"),
            "page_token",
        ),
        (format!("{base}?page_token=zz"), "page_token"),
        (format!("{base}?status=done"), "status"),
        (format!("{base}?source=interactive"), "source"),
        (format!("{base}?person=ws_1"), "person"),
        (format!("{base}?from=yesterday"), "from"),
        (format!("{base}?page_size=0"), "page_size"),
    ] {
        let (status, body) = get(&app, &uri).await?;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{uri}: {body}");
        assert_eq!(body["error"]["code"], "invalid_request", "{uri}: {body}");
        let fields: Vec<&str> = body["error"]["details"]
            .as_array()
            .map(|fs| fs.iter().filter_map(|p| p["field"].as_str()).collect())
            .unwrap_or_default();
        assert!(fields.contains(&field) || field.is_empty(), "{uri}: {body}");
    }
    let (status, _) = get(&app, &format!("{base}?colour=red")).await?;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = get(&app, "/api/v1/w/not-a-ws/queries").await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let anonymous = self::app(&f, None, &[])?;
    let (status, _) = get(&anonymous, &base).await?;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    Ok(())
}

#[test]
fn the_entries_make_a_public_document_with_their_filters() -> Result<(), String> {
    let table = RouteTable::new(query_entries()).map_err(|p| format!("{p:?}"))?;
    let doc = document(&table, Surface::Public).map_err(|p| format!("{p:?}"))?;
    let parameters = doc["paths"]["/api/v1/w/{ws}/queries"]["get"]["parameters"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let names: Vec<&str> = parameters
        .iter()
        .filter_map(|p| p["name"].as_str())
        .collect();
    assert_eq!(
        names,
        [
            "ws",
            "page_size",
            "page_token",
            "person",
            "status",
            "compute",
            "source",
            "reported_by",
            "from",
            "to"
        ]
    );
    let status = parameters
        .iter()
        .find(|p| p["name"] == "status")
        .cloned()
        .unwrap_or_default();
    // A query parameter is a request: its enum stays closed, with the open marker (no `anyOf`).
    assert_eq!(status["schema"]["enum"][0], "queued");
    assert_eq!(status["schema"].get("anyOf"), None);
    assert_eq!(status["schema"]["x-krishiv-open"], true);
    let from = parameters
        .iter()
        .find(|p| p["name"] == "from")
        .cloned()
        .unwrap_or_default();
    assert_eq!(from["schema"]["format"], "date-time");
    assert!(doc["paths"]["/api/v1/w/{ws}/queries/{query_id}"]["get"].is_object());
    Ok(())
}
