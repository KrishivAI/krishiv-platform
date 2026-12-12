// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! The workspace's usage over HTTP on a real Postgres (BI-T14's open part; `KRISHIV_PLATFORM_TEST_DATABASE_URL`):
//! the phase-1 answer says `basis: "queries"` and `compute_hours: null`; its sums equal the `query_history` rows
//! of the range (another workspace's rows and rows outside the range are not counted); an admin's groups cover
//! every query, a member's only their own (as principal or as actor); groups past the limit are cut and still
//! counted; the refusals.

use std::error::Error;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::{Extension, Router};
use jiff::{SignedDuration, Timestamp};
use krishiv_platform_api::access::{AccessCheck, CheckFuture, HoldsCheck, HoldsFuture};
use krishiv_platform_api::usage::{GROUP_LIMIT, Usage, mount_usage, usage_entries};
use krishiv_platform_api::{ApiRouter, Caller, FrameConfig, Listener, RouteTable};
use krishiv_platform_store::clock::SystemClock;
use krishiv_platform_testkit::TestDb;
use krishiv_platform_types::{ApiError, ErrorCode, PersonId, PlatformId, WorkspaceId};
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

struct Fixture {
    db: TestDb,
    caller: Caller,
    ws: Uuid,
    other_ws: Uuid,
}

async fn fixture() -> Result<Fixture, Box<dyn Error>> {
    let db = TestDb::new().await?;
    let caller = Caller {
        org_id: Uuid::new_v4(),
        principal_id: Uuid::new_v4(),
    };
    let (ws, other_ws) = (Uuid::new_v4(), Uuid::new_v4());
    let mut tx = db.store.organization(caller.org_id).await?;
    sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, 'o', 'o')")
        .bind(caller.org_id)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO endpoint_labels (region, label) VALUES ('local', 'w'), ('local', 'v')",
    )
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region) \
         VALUES ($1, $2, 'w', 'w', 'w', 'local'), ($1, $3, 'v', 'v', 'v', 'local')",
    )
    .bind(caller.org_id)
    .bind(ws)
    .bind(other_ws)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Fixture {
        db,
        caller,
        ws,
        other_ws,
    })
}

/// One ended query: its id, workspace, how long ago it ended, the principal (id, kind), the actor (id, kind),
/// compute, job, and its wall, CPU and scanned bytes (`None`: a platform row of a lost member).
struct Row<'a> {
    query: &'a str,
    ws: Uuid,
    ago_hours: i64,
    principal: (&'a str, &'a str),
    actor: Option<(&'a str, &'a str)>,
    compute: &'a str,
    job: Option<&'a str>,
    usage: Option<(i64, i64, i64)>,
}

async fn insert(f: &Fixture, rows: &[Row<'_>]) -> TestResult {
    let mut admin = f.db.connect_admin().await?;
    for r in rows {
        sqlx::query(
            "INSERT INTO query_history (org_id, workspace_id, compute_id, compute_name, session_id, query_id, \
             ended_at, member_id, principal_id, principal_name, principal_kind, actor_id, actor_name, actor_kind, \
             state, job_id, wall_ns, cpu_ns, bytes_scanned, seq, ended_by) \
             VALUES ($1, $2, $3, $3 || '-name', 's', $4, now() - make_interval(hours => $5), 'm', $6, \
             $6 || '-name', $7, $8, $8 || '-name', $9, 'finished', $10, $11, $12, $13, \
             CASE WHEN $11 IS NULL THEN NULL ELSE 1 END, CASE WHEN $11 IS NULL THEN 'platform' ELSE 'engine' END)",
        )
        .bind(f.caller.org_id)
        .bind(r.ws)
        .bind(r.compute)
        .bind(r.query)
        .bind(i32::try_from(r.ago_hours)?)
        .bind(r.principal.0)
        .bind(r.principal.1)
        .bind(r.actor.map(|a| a.0))
        .bind(r.actor.map(|a| a.1))
        .bind(r.job)
        .bind(r.usage.map(|u| u.0))
        .bind(r.usage.map(|u| u.1))
        .bind(r.usage.map(|u| u.2))
        .execute(&mut admin)
        .await?;
    }
    Ok(())
}

/// The access of the test: the route's decision (`use`) per `using` (`None` allows), and the handler's question
/// (`manage`, never recorded) per `managing`; both count their calls, so a request that asked the recording
/// decision twice fails a test.
struct Decide {
    using: Option<ApiError>,
    managing: Result<bool, ApiError>,
    checks: AtomicUsize,
    questions: AtomicUsize,
}

impl Decide {
    fn new(using: Option<ApiError>, managing: Result<bool, ApiError>) -> Self {
        Self {
            using,
            managing,
            checks: AtomicUsize::new(0),
            questions: AtomicUsize::new(0),
        }
    }

    fn member() -> Self {
        Self::new(None, Ok(false))
    }

    fn admin() -> Self {
        Self::new(None, Ok(true))
    }

    /// The calls so far: (recorded decisions, questions).
    fn calls(&self) -> (usize, usize) {
        (
            self.checks.load(Ordering::SeqCst),
            self.questions.load(Ordering::SeqCst),
        )
    }
}

impl AccessCheck for Decide {
    fn check<'a>(
        &'a self,
        _caller: &'a Caller,
        verb: &'static str,
        resource_kind: &'static str,
        _entry: &'static krishiv_platform_api::RouteEntry,
        params: &'a [(String, String)],
    ) -> CheckFuture<'a> {
        self.checks.fetch_add(1, Ordering::SeqCst);
        let refused = match (verb, resource_kind) {
            ("use", "workspace") => self.using.clone(),
            _ => Some(ApiError::new(ErrorCode::Internal, "unexpected verb")),
        };
        let named = params.iter().any(|(k, _)| k == "ws");
        Box::pin(async move {
            if !named {
                return Err(ApiError::new(ErrorCode::Internal, "no ws parameter"));
            }
            refused.map_or(Ok(()), Err)
        })
    }
}

impl HoldsCheck for Decide {
    fn holds<'a>(
        &'a self,
        _caller: &'a Caller,
        verb: &'static str,
        resource_kind: &'static str,
        params: &'a [(String, String)],
    ) -> HoldsFuture<'a> {
        self.questions.fetch_add(1, Ordering::SeqCst);
        let answer = match (verb, resource_kind) {
            ("manage", "workspace") => self.managing.clone(),
            _ => Err(ApiError::new(ErrorCode::Internal, "unexpected verb")),
        };
        let named = params.iter().any(|(k, _)| k == "ws");
        Box::pin(async move {
            if !named {
                return Err(ApiError::new(ErrorCode::Internal, "no ws parameter"));
            }
            answer
        })
    }
}

fn build(f: &Fixture, caller: Option<Caller>, access: Decide) -> Result<Router, Box<dyn Error>> {
    Ok(build_counted(f, caller, access)?.0)
}

/// As [`build`], with the access double to read its call counts.
fn build_counted(
    f: &Fixture,
    caller: Option<Caller>,
    access: Decide,
) -> Result<(Router, Arc<Decide>), Box<dyn Error>> {
    let decide = Arc::new(access);
    let access: Arc<dyn AccessCheck> = decide.clone();
    let usage = Usage::new(f.db.store.clone(), Arc::new(SystemClock), decide.clone());
    let table = RouteTable::new(usage_entries()).map_err(|p| format!("{p:?}"))?;
    let mut router = ApiRouter::new(table, Listener::Public).access(access);
    if let Some(c) = caller {
        router = router.authenticate(Extension(c));
    }
    Ok((
        mount_usage(router, &usage)?.finish((), FrameConfig::default())?,
        decide,
    ))
}

async fn get(app: &Router, uri: &str) -> Result<(StatusCode, Value), Box<dyn Error>> {
    let response = app
        .clone()
        .oneshot(Request::builder().uri(uri).body(Body::empty())?)
        .await?;
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 22).await?;
    Ok((status, serde_json::from_slice(&bytes)?))
}

/// The last `days` days up to an hour from now, as query parameters.
fn range(days: i64) -> Result<String, Box<dyn Error>> {
    let to = Timestamp::now().checked_add(SignedDuration::from_hours(1))?;
    let from = to.checked_sub(SignedDuration::from_hours(days * 24))?;
    Ok(format!("from={from}&to={to}"))
}

fn uri(ws: Uuid, query: &str) -> String {
    format!("/api/v1/w/{}/usage?{query}", WorkspaceId::from_uuid(ws))
}

fn me(f: &Fixture) -> String {
    PersonId::from_uuid(f.caller.principal_id).to_string()
}

/// Two days of queries: the caller's own (one with no usage columns), one the caller ran as an agent actor (the
/// actor branch; `actor_kind` is only `service` or `agent`), another person's, one outside the range and one in
/// another workspace.
async fn seed(f: &Fixture) -> TestResult {
    let me = me(f);
    insert(
        f,
        &[
            Row {
                query: "q1",
                ws: f.ws,
                ago_hours: 1,
                principal: (&me, "person"),
                actor: None,
                compute: "c1",
                job: None,
                usage: Some((10, 7, 100)),
            },
            Row {
                query: "q2",
                ws: f.ws,
                ago_hours: 2,
                principal: (&me, "person"),
                actor: None,
                compute: "c2",
                job: Some("job_a"),
                usage: None,
            },
            Row {
                query: "q3",
                ws: f.ws,
                ago_hours: 26,
                principal: ("usr_other", "person"),
                actor: Some((&me, "agent")),
                compute: "c1",
                job: None,
                usage: Some((20, 5, 1_000)),
            },
            Row {
                query: "q4",
                ws: f.ws,
                ago_hours: 27,
                principal: ("usr_other", "person"),
                actor: None,
                compute: "c1",
                job: Some("job_a"),
                usage: Some((40, 30, 9)),
            },
            Row {
                query: "q5",
                ws: f.ws,
                ago_hours: 24 * 6,
                principal: (&me, "person"),
                actor: None,
                compute: "c1",
                job: None,
                usage: Some((1, 1, 1)),
            },
            Row {
                query: "q6",
                ws: f.other_ws,
                ago_hours: 1,
                principal: (&me, "person"),
                actor: None,
                compute: "c1",
                job: None,
                usage: Some((1, 1, 1)),
            },
        ],
    )
    .await
}

#[tokio::test]
async fn phase_one_sums_equal_the_range_rows_and_say_queries_basis() -> TestResult {
    let f = fixture().await?;
    seed(&f).await?;
    let app = build(&f, Some(f.caller), Decide::admin())?;
    let (status, body) = get(&app, &uri(f.ws, &range(3)?)).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["basis"], "queries");
    assert_eq!(body["scope"], "workspace");
    assert!(body["compute_hours"].is_null());
    assert_eq!(body["group_by"], json!([]));
    assert_eq!(body["groups"], json!([]));
    assert_eq!(body["truncated"], false);
    // q1 to q4: q5 ended before the range, q6 in another workspace; q2 counts as a query with no time.
    assert_eq!(
        body["totals"],
        json!({"queries": 4, "wall_ns": 70, "cpu_ns": 42, "bytes_scanned": 1_109, "compute_hours": null})
    );
    Ok(())
}

#[tokio::test]
async fn an_admin_groups_every_query_by_person_compute_and_job() -> TestResult {
    let f = fixture().await?;
    seed(&f).await?;
    let me = me(&f);
    let (app, decide) = build_counted(&f, Some(f.caller), Decide::admin())?;
    let (status, body) = get(
        &app,
        &uri(f.ws, &format!("group_by=job,person,compute&{}", range(3)?)),
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    // One recorded decision (the route's), one question (the handler's), per request.
    assert_eq!(decide.calls(), (1, 1));
    assert_eq!(body["group_by"], json!(["person", "job", "compute"]));
    let groups: Vec<(Value, Value, Value, Value)> = body["groups"]
        .as_array()
        .ok_or("no groups")?
        .iter()
        .map(|g| {
            (
                g["person"].clone(),
                g["job"].clone(),
                g["compute"].clone(),
                g["queries"].clone(),
            )
        })
        .collect();
    let mut expected = vec![
        (json!(me), Value::Null, json!("c1"), json!(1)),
        (json!(me), json!("job_a"), json!("c2"), json!(1)),
        (json!("usr_other"), Value::Null, json!("c1"), json!(1)),
        (json!("usr_other"), json!("job_a"), json!("c1"), json!(1)),
    ];
    // The answer's order: person, then job (nulls last), then compute.
    expected.sort_by(|a, b| {
        a.0.as_str()
            .cmp(&b.0.as_str())
            .then_with(|| a.1.is_null().cmp(&b.1.is_null()))
    });
    assert_eq!(groups, expected);
    let first = &body["groups"][0];
    assert_eq!(first["person_kind"], "person");
    assert!(first["day"].is_null() && first["agent"].is_null());
    assert_eq!(
        body["groups"]
            .as_array()
            .ok_or("no groups")?
            .iter()
            .filter(|g| g["compute"] == "c1")
            .map(|g| g["compute_name"].clone())
            .collect::<Vec<_>>(),
        vec![json!("c1-name"); 3]
    );
    Ok(())
}

#[tokio::test]
async fn a_member_sees_only_their_own_queries_as_principal_or_actor() -> TestResult {
    let f = fixture().await?;
    seed(&f).await?;
    let me = me(&f);
    let (app, decide) = build_counted(&f, Some(f.caller), Decide::member())?;
    let (status, body) = get(
        &app,
        &uri(f.ws, &format!("group_by=person,agent,day&{}", range(3)?)),
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    // Not an admin is a question's answer, not a second (recorded, refused) decision.
    assert_eq!(decide.calls(), (1, 1));
    assert_eq!(body["scope"], "own");
    // q1, q2 (theirs) and q3 (they acted as the agent); never q4.
    assert_eq!(body["totals"]["queries"], 3);
    assert_eq!(body["totals"]["wall_ns"], 30);
    let groups = body["groups"].as_array().ok_or("no groups")?;
    assert!(
        groups
            .iter()
            .all(|g| g["person"] == json!(me) || g["agent"] == json!(me)),
        "{body}"
    );
    let agent = groups
        .iter()
        .find(|g| g["agent"] == json!(me))
        .ok_or("no agent group")?;
    assert_eq!(agent["person"], "usr_other");
    assert_eq!(agent["agent_name"], format!("{me}-name"));
    assert_eq!(agent["queries"], 1);
    let days: Vec<&str> = groups.iter().filter_map(|g| g["day"].as_str()).collect();
    assert!(days.windows(2).all(|w| w[0] <= w[1]), "{days:?}");
    assert!(days.iter().all(|d| d.len() == 10), "{days:?}");
    Ok(())
}

#[tokio::test]
async fn groups_past_the_limit_are_cut_and_still_counted() -> TestResult {
    let f = fixture().await?;
    let mut admin = f.db.connect_admin().await?;
    let n = i32::try_from(GROUP_LIMIT + 5)?;
    sqlx::query(
        "INSERT INTO query_history (org_id, workspace_id, compute_id, session_id, query_id, ended_at, member_id, \
         principal_id, state, job_id, wall_ns, seq, ended_by) \
         SELECT $1, $2, 'c', 's', 'q' || i, now() - interval '1 hour', 'm', 'usr_x', 'finished', \
                'job_' || lpad(i::text, 5, '0'), 2, 1, 'engine' \
         FROM generate_series(1, $3) AS i",
    )
    .bind(f.caller.org_id)
    .bind(f.ws)
    .bind(n)
    .execute(&mut admin)
    .await?;
    let app = build(&f, Some(f.caller), Decide::admin())?;
    let (status, body) = get(&app, &uri(f.ws, &format!("group_by=job&{}", range(1)?))).await?;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["truncated"], true);
    let groups = body["groups"].as_array().ok_or("no groups")?;
    assert_eq!(groups.len(), GROUP_LIMIT);
    assert_eq!(groups[0]["job"], "job_00001");
    assert_eq!(body["totals"]["queries"], n);
    assert_eq!(body["totals"]["wall_ns"], 2 * n);
    Ok(())
}

#[tokio::test]
async fn the_refusals() -> TestResult {
    let f = fixture().await?;
    let range = range(3)?;
    let anonymous = build(&f, None, Decide::admin())?;
    assert_eq!(
        get(&anonymous, &uri(f.ws, &range)).await?.0,
        StatusCode::UNAUTHORIZED
    );
    let app = build(&f, Some(f.caller), Decide::admin())?;
    for query in [
        "group_by=team".to_owned(),
        "from=yesterday".to_owned(),
        "from=2020-01-01T00:00:00Z".to_owned(),
        format!("{range}&page_token=x"),
    ] {
        let (status, body) = get(&app, &uri(f.ws, &query)).await?;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{query}: {body}");
    }
    let (status, _) = get(
        &app,
        &format!("/api/v1/w/op_00000000000000000000000000/usage?{range}"),
    )
    .await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let hidden = build(
        &f,
        Some(f.caller),
        Decide::new(Some(ApiError::not_found()), Ok(true)),
    )?;
    assert_eq!(
        get(&hidden, &uri(f.ws, &range)).await?.0,
        StatusCode::NOT_FOUND
    );
    // The admin question that cannot be decided is the answer, never "not an admin".
    let undecided = build(
        &f,
        Some(f.caller),
        Decide::new(None, Err(ApiError::new(ErrorCode::Unavailable, "down"))),
    )?;
    assert_eq!(
        get(&undecided, &uri(f.ws, &range)).await?.0,
        StatusCode::SERVICE_UNAVAILABLE
    );
    Ok(())
}

#[tokio::test]
async fn a_group_is_named_as_its_latest_row() -> TestResult {
    // Review 774db99 finding 3: a rename from "Zoe" to "Ann" shows "Ann" (not the lexically largest name).
    // Review 74e42d6 P3: a later row with no names (read before its `Submitted`) hides neither name.
    let f = fixture().await?;
    let mut admin = f.db.connect_admin().await?;
    sqlx::query(
        "INSERT INTO query_history (org_id, workspace_id, compute_id, compute_name, session_id, query_id, ended_at, \
         member_id, principal_id, principal_name, principal_kind, state, wall_ns, seq, ended_by) \
         VALUES ($1, $2, 'c', 'zeta', 's', 'old', now() - interval '2 hours', 'm', 'usr_z', 'Zoe', 'person', \
                 'finished', 1, 1, 'engine'), \
                ($1, $2, 'c', 'alpha', 's', 'new', now() - interval '1 hour', 'm', 'usr_z', 'Ann', 'person', \
                 'finished', 1, 1, 'engine'), \
                ($1, $2, 'c', NULL, 's', 'nameless', now() - interval '30 minutes', 'm', 'usr_z', NULL, NULL, \
                 'finished', 1, 1, 'engine')",
    )
    .bind(f.caller.org_id)
    .bind(f.ws)
    .execute(&mut admin)
    .await?;
    let app = build(&f, Some(f.caller), Decide::admin())?;
    let (status, body) = get(
        &app,
        &uri(f.ws, &format!("group_by=person,compute&{}", range(1)?)),
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    let groups = body["groups"].as_array().ok_or("no groups")?;
    assert_eq!(groups.len(), 1, "{body}");
    assert_eq!(groups[0]["person_name"], "Ann");
    assert_eq!(groups[0]["compute_name"], "alpha");
    Ok(())
}
