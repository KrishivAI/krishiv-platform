// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The workspace's usage over HTTP on a real Postgres (BI-T14's open part; `KRISHIV_PLATFORM_TEST_DATABASE_URL`):
//! the phase-1 answer says `basis: "queries"` and `compute_hours: null`; its sums equal the `query_history` rows
//! of the range (another workspace's rows and rows outside the range are not counted); an admin's groups cover
//! every query, a member's only their own (as principal or as actor); groups past the limit are cut and still
//! counted; the refusals.

use std::collections::BTreeMap;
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
use krishiv_platform_types::{
    ApiError, ComputeId, ErrorCode, PersonId, PlatformId, TeamId, WorkspaceId,
};
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

/// A compute as the history stores it; in the order of the groups it stands between "c1" and "c3".
const STORED_COMPUTE: &str = "c2932a6c-1d78-7c9f-8c69-6e5dbd4cea30";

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
    let usage = Usage::new(f.db.store.clone(), Arc::new(SystemClock), decide.clone())
        .rates(BTreeMap::from([("S".to_owned(), 100), ("M".to_owned(), 7)]));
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
                compute: STORED_COMPUTE,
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
async fn the_sums_equal_the_range_rows() -> TestResult {
    let f = fixture().await?;
    seed(&f).await?;
    let app = build(&f, Some(f.caller), Decide::admin())?;
    let (status, body) = get(&app, &uri(f.ws, &range(3)?)).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["basis"], "hours");
    assert_eq!(body["scope"], "workspace");
    assert_eq!(body["group_by"], json!([]));
    assert_eq!(body["groups"], json!([]));
    assert_eq!(body["truncated"], false);
    // q1 to q4: q5 ended before the range, q6 in another workspace; q2 counts as a query with no time.
    assert_eq!(
        body["totals"],
        json!({"queries": 4, "wall_ns": 70, "cpu_ns": 42, "bytes_scanned": 1_109, "compute_hours": 0.0,
               "core_hours": 0.0, "cost": 0})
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
        (
            json!(me),
            json!("job_a"),
            // As the list of computes writes it, not the UUID that the history stores.
            json!(ComputeId::from_uuid(STORED_COMPUTE.parse()?).to_string()),
            json!(1),
        ),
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
        "group_by=teams".to_owned(),
        "group_by=tag:Project".to_owned(),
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

const TEAM: Uuid = Uuid::from_u128(7);

/// One row of `usage_hours`: minutes of one party in the hour that began `ago_hours` ago (cut to the hour).
#[derive(Clone, Copy)]
struct Hour<'a> {
    ago_hours: i32,
    compute: &'a str,
    size: (&'a str, Option<i32>),
    /// The query and its principal; `None` for the time without one.
    query: Option<(&'a str, &'a str)>,
    attribution: &'a str,
    billable: bool,
    minutes: i64,
    by_wall: i64,
    project: Option<&'a str>,
    team: Option<Uuid>,
    corrects: bool,
}

const HOUR: Hour<'static> = Hour {
    ago_hours: 5,
    compute: "c1",
    size: ("S", Some(8)),
    query: None,
    attribution: "idle",
    billable: true,
    minutes: 0,
    by_wall: 0,
    project: None,
    team: None,
    corrects: false,
};

async fn insert_hours(f: &Fixture, rows: &[Hour<'_>]) -> TestResult {
    let mut admin = f.db.connect_admin().await?;
    for h in rows {
        let tags = h
            .project
            .map_or_else(|| json!({}), |p| json!({"project": p}));
        sqlx::query(
            "INSERT INTO usage_hours (org_id, workspace_id, hour_start, compute_id, compute_name, member_id, \
             compute_size, size_cores, billable, attribution, session_id, query_id, principal_id, principal_name, \
             principal_kind, cost_tags, owner_team_id, quantity_us, wall_us, corrects_hour_start) \
             SELECT $1, $2, h, $4, $4 || '-name', 'm', $5, $6, $7, $8, CASE WHEN $9 IS NOT NULL THEN 's' END, $9, \
                    $10, $10 || '-name', CASE WHEN $10 IS NOT NULL THEN 'person' END, $11, $12, \
                    $13 * 60000000, $14 * 60000000, CASE WHEN $15 THEN h - interval '3 days' END \
             FROM (SELECT date_trunc('hour', now() - make_interval(hours => $3), 'UTC') AS h) t",
        )
        .bind(f.caller.org_id)
        .bind(f.ws)
        .bind(h.ago_hours)
        .bind(h.compute)
        .bind(h.size.0)
        .bind(h.size.1)
        .bind(h.billable)
        .bind(h.attribution)
        .bind(h.query.map(|q| q.0))
        .bind(h.query.map(|q| q.1))
        .bind(tags)
        .bind(h.team)
        .bind(h.minutes)
        .bind(h.by_wall)
        .bind(h.corrects)
        .execute(&mut admin)
        .await?;
    }
    Ok(())
}

/// 60 minutes of c1 (S, 8 cores): 30 of q1 (the caller's, `apollo`), 15 of q4 (another person's, a value past the
/// limit), 10 idle, 5 not attributed. 26 minutes of c2 (M, 2 cores, the team's, `apollo`), idle: 20 that cost and 6
/// that do not. A correction pair of 4 minutes for q4.
async fn seed_hours(f: &Fixture) -> TestResult {
    seed(f).await?;
    let me = me(f);
    let query = Hour {
        attribution: "query",
        ..HOUR
    };
    let c2 = Hour {
        compute: STORED_COMPUTE,
        size: ("M", Some(2)),
        project: Some("apollo"),
        team: Some(TEAM),
        ..HOUR
    };
    insert_hours(
        f,
        &[
            Hour {
                query: Some(("q1", &me)),
                minutes: 30,
                by_wall: 9,
                project: Some("apollo"),
                ..query
            },
            Hour {
                query: Some(("q4", "usr_other")),
                minutes: 15,
                project: Some(""),
                ..query
            },
            Hour {
                minutes: 10,
                ..HOUR
            },
            Hour {
                attribution: "not_attributed",
                minutes: 5,
                ..HOUR
            },
            Hour { minutes: 20, ..c2 },
            Hour {
                minutes: 6,
                billable: false,
                ..c2
            },
            Hour {
                query: Some(("q4", "usr_other")),
                attribution: "late_correction",
                minutes: 4,
                project: Some(""),
                corrects: true,
                ..HOUR
            },
            Hour {
                attribution: "not_attributed",
                minutes: -4,
                corrects: true,
                ..HOUR
            },
        ],
    )
    .await
}

/// Hours as minutes, to a thousandth.
fn minutes(hours: &Value) -> f64 {
    (hours.as_f64().unwrap_or(f64::NAN) * 60_000.0).round() / 1_000.0
}

/// Kind, the key's value, queries, minutes of running time, minutes times cores, cost.
type Line = (Value, Value, i64, f64, f64, i64);

/// The groups, each as a [`Line`] of `key`.
fn figures(body: &Value, key: &str) -> Result<Vec<Line>, String> {
    Ok(body["groups"]
        .as_array()
        .ok_or("no groups")?
        .iter()
        .map(|g| {
            (
                g["kind"].clone(),
                g[key].clone(),
                g["queries"].as_i64().unwrap_or(-1),
                minutes(&g["compute_hours"]),
                minutes(&g["core_hours"]),
                g["cost"].as_i64().unwrap_or(-1),
            )
        })
        .collect())
}

#[tokio::test]
async fn the_groups_hold_all_running_time_and_add_up_to_the_total() -> TestResult {
    let f = fixture().await?;
    seed_hours(&f).await?;
    let me = me(&f);
    let mut admin = f.db.connect_admin().await?;
    sqlx::query(
        "INSERT INTO principals (org_id, id, kind, name, name_key) VALUES ($1, $2, 'team', 'Core', 'core')",
    )
    .bind(f.caller.org_id)
    .bind(TEAM)
    .execute(&mut admin)
    .await?;
    let app = build(&f, Some(f.caller), Decide::admin())?;
    let read = async |group_by: &str| -> Result<Value, Box<dyn Error>> {
        let (status, body) = get(
            &app,
            &uri(f.ws, &format!("group_by={group_by}&{}", range(3)?)),
        )
        .await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["totals"]["queries"], 4);
        // 60 minutes of S at 100 an hour, 20 of M at 7 (2.3), each rounded down.
        assert_eq!(body["cost"], 102, "{group_by}");
        assert_eq!(minutes(&body["compute_hours"]), 86.0);
        assert_eq!(minutes(&body["core_hours"]), 60.0 * 8.0 + 20.0 * 2.0);
        Ok(body)
    };
    let (value, none, other) = (json!("value"), json!("none"), json!("other"));

    let body = read("person").await?;
    assert_eq!(
        figures(&body, "person")?,
        [
            (value.clone(), json!(me), 2, 30.0, 240.0, 50),
            (value.clone(), json!("usr_other"), 2, 19.0, 152.0, 32),
            (json!("idle"), Value::Null, 0, 36.0, 120.0, 19),
            (json!("not_attributed"), Value::Null, 0, 1.0, 8.0, 1),
        ]
    );
    assert_eq!(
        (body["wall_share"].as_f64().ok_or("no share")? * 4_900.0).round(),
        900.0
    );
    assert_eq!(body["other_keys"], json!(["project"]));
    assert_eq!(body["idle_basis"], "inferred");
    assert_eq!(body["job_attribution"], json!({"task_kinds": ["sql"]}));

    // The idle time of a compute counts for its tag and its team, as in a budget of them.
    let body = read("tag:project").await?;
    assert_eq!(
        figures(&body, "tag")?,
        [
            (value.clone(), json!("apollo"), 1, 56.0, 280.0, 52),
            (none.clone(), Value::Null, 2, 11.0, 88.0, 18),
            (other, Value::Null, 1, 19.0, 152.0, 32),
        ]
    );
    let body = read("team").await?;
    let team = TeamId::from_uuid(TEAM).to_string();
    assert_eq!(
        figures(&body, "team")?,
        [
            (value.clone(), json!(team), 0, 26.0, 40.0, 2),
            (none, Value::Null, 4, 60.0, 480.0, 100),
        ]
    );
    assert_eq!(body["groups"][0]["team_name"], "Core");
    let body = read("compute").await?;
    let stored = ComputeId::from_uuid(STORED_COMPUTE.parse()?).to_string();
    assert_eq!(
        figures(&body, "compute")?,
        [
            (value.clone(), json!("c1"), 3, 60.0, 480.0, 100),
            (value, json!(stored), 1, 26.0, 40.0, 2),
        ]
    );
    Ok(())
}

#[tokio::test]
async fn a_member_sees_their_own_time_and_the_idle_time_of_their_teams() -> TestResult {
    let f = fixture().await?;
    seed_hours(&f).await?;
    let mut admin = f.db.connect_admin().await?;
    sqlx::query(
        "INSERT INTO computes (org_id, workspace_id, id, name, name_key, endpoint_label, kind, size, profile, \
         backend, spark_version, owner_principal, created_by, url) \
         VALUES ($1, $2, $3, 'Old', 'old', repeat('a', 26), 'sql', 'S', 'p', 'registered', '4.2', $3, $3, 'sc://old.example:443/;use_ssl=true')",
    )
    .bind(f.caller.org_id)
    .bind(f.ws)
    .bind(TEAM)
    .execute(&mut admin)
    .await?;
    let uri = uri(f.ws, &format!("group_by=team,tag:project&{}", range(3)?));
    let member = build(&f, Some(f.caller), Decide::member())?;
    let (status, body) = get(&member, &uri).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    // q1 only: neither q4's time nor its tag's group, and no idle time.
    assert_eq!(body["compute_hours"], 0.5);
    assert_eq!(body["other_keys"], json!([]));
    assert_eq!(body["not_metered_computes"], json!([]));

    // What that compute says of its own queries: two in the range, one of them with no CPU time, and one before it.
    let (_, before) = get(&build(&f, Some(f.caller), Decide::admin())?, &uri).await?;
    assert_eq!(before["reported_by_computes"], json!([]));
    sqlx::query(
        "INSERT INTO query_history (org_id, workspace_id, compute_id, session_id, query_id, ended_at, member_id, \
         principal_id, state, wall_ns, cpu_ns, seq, ended_by, reported_by) \
         SELECT $1, $2, $3::uuid::text, 's', 'claim' || i, now() - make_interval(hours => h), 'registered', \
                $3::uuid::text, 'finished', 5, cpu, 1, 'engine', 'compute' \
         FROM (VALUES (1, 1, 900::bigint), (2, 1, NULL), (3, 24 * 5, 900)) AS v (i, h, cpu)",
    )
    .bind(f.caller.org_id)
    .bind(f.ws)
    .bind(TEAM)
    .execute(&mut admin)
    .await?;
    let (_, body) = get(&member, &uri).await?;
    assert_eq!(body["reported_by_computes"], json!([]), "no admin");
    let (_, mut after) = get(&build(&f, Some(f.caller), Decide::admin())?, &uri).await?;
    assert_eq!(
        after["reported_by_computes"].take(),
        json!([{"id": ComputeId::from_uuid(TEAM).to_string(), "name": "Old", "queries": 2, "cpu_ns": 900}])
    );
    // And no other figure moved.
    for figure in ["totals", "groups", "compute_hours", "not_metered_computes"] {
        assert_eq!(after[figure], before[figure], "{figure}");
    }

    // The compute chooses what it reports: a sum past `i64` is bounded, and no CPU time at all stays none.
    for (cpu, shown) in [(Some(i64::MAX), json!(i64::MAX)), (None, json!(null))] {
        sqlx::query("UPDATE query_history SET cpu_ns = $1 WHERE reported_by = 'compute'")
            .bind(cpu)
            .execute(&mut admin)
            .await?;
        let (status, body) = get(&build(&f, Some(f.caller), Decide::admin())?, &uri).await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["reported_by_computes"][0]["cpu_ns"], shown);
    }

    sqlx::query(
        "INSERT INTO principals (org_id, id, kind, name, name_key, email, email_key) \
         VALUES ($1, $2, 'team', 'Core', 'core', NULL, NULL), ($1, $3, 'person', 'Ann', 'ann', 'a@b.c', 'a@b.c')",
    )
    .bind(f.caller.org_id)
    .bind(TEAM)
    .bind(f.caller.principal_id)
    .execute(&mut admin)
    .await?;
    sqlx::query("INSERT INTO team_members (org_id, team_id, principal_id) VALUES ($1, $2, $3)")
        .bind(f.caller.org_id)
        .bind(TEAM)
        .bind(f.caller.principal_id)
        .execute(&mut admin)
        .await?;
    let (_, body) = get(&member, &uri).await?;
    assert_eq!(minutes(&body["compute_hours"]), 56.0, "{body}");

    let app = build(&f, Some(f.caller), Decide::admin())?;
    let (_, body) = get(&app, &uri).await?;
    assert_eq!(
        body["not_metered_computes"],
        json!([{"id": ComputeId::from_uuid(TEAM).to_string(), "name": "Old"}])
    );
    Ok(())
}

#[tokio::test]
async fn a_figure_that_would_be_a_part_is_null_and_says_why() -> TestResult {
    let f = fixture().await?;
    seed_hours(&f).await?;
    let app = build(&f, Some(f.caller), Decide::admin())?;
    // The hours before the 35th day are gone.
    let (status, body) = get(&app, &uri(f.ws, &range(40)?)).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["basis"], "queries");
    assert_eq!(body["totals"]["queries"], 5);
    for field in ["compute_hours", "core_hours", "cost", "wall_share"] {
        assert!(body[field].is_null(), "{field}: {body}");
    }
    for key in ["team", "tag:project"] {
        let (status, _) = get(&app, &uri(f.ws, &format!("group_by={key}&{}", range(40)?))).await?;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{key}");
    }

    insert_hours(
        &f,
        &[Hour {
            compute: "c3",
            size: ("gone", None),
            minutes: 60,
            ..HOUR
        }],
    )
    .await?;
    let (_, body) = get(&app, &uri(f.ws, &format!("group_by=compute&{}", range(3)?))).await?;
    assert_eq!(body["cores_missing_sizes"], json!(["gone"]));
    assert_eq!(body["cost_missing_sizes"], json!(["gone"]));
    assert!(
        body["core_hours"].is_null() && body["cost"].is_null(),
        "{body}"
    );
    assert_eq!(minutes(&body["compute_hours"]), 146.0);
    // The other groups keep their core-hours; a cost is all or nothing.
    assert_eq!(body["groups"][0]["core_hours"], 8.0);
    assert!(body["groups"][0]["cost"].is_null());
    assert!(body["groups"][2]["core_hours"].is_null());
    Ok(())
}

#[tokio::test]
async fn a_range_is_final_when_none_of_its_hours_changes_any_more() -> TestResult {
    let f = fixture().await?;
    let mut admin = f.db.connect_admin().await?;
    let app = build(&f, Some(f.caller), Decide::admin())?;
    let now = Timestamp::now();
    let is_final = async |ago_hours: i64| -> Result<Value, Box<dyn Error>> {
        let to = now.checked_sub(SignedDuration::from_hours(ago_hours))?;
        let from = to.checked_sub(SignedDuration::from_hours(24))?;
        Ok(get(&app, &uri(f.ws, &format!("from={from}&to={to}")))
            .await?
            .1["is_final"]
            .clone())
    };
    assert_eq!(
        (is_final(1).await?, is_final(3).await?),
        (json!(false), json!(true))
    );
    sqlx::query(
        "INSERT INTO usage_hour_state (org_id, workspace_id, compute_id, member_id, hour_start, declared_keys) \
         VALUES ($1, $2, 'c', 'm', date_trunc('hour', now() - interval '9 hours', 'UTC'), '{}')",
    )
    .bind(f.caller.org_id)
    .bind(f.ws)
    .execute(&mut admin)
    .await?;
    assert_eq!(
        (is_final(3).await?, is_final(12).await?),
        (json!(false), json!(true))
    );
    Ok(())
}
