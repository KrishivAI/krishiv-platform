// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! A table load's statement against a migrated Postgres and a scripted engine: it is submitted at most once, each
//! end says whether something may have been written, and only a preview's rows are kept and read.

use std::collections::VecDeque;
use std::error::Error;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use jiff::Timestamp;
use krishiv_platform_api::Caller;
use krishiv_platform_api::audited::Recorder;
use krishiv_platform_computes::claims::ComputeKey;
use krishiv_platform_computes::start::Outside;
use krishiv_platform_computes::statement_api::{
    CancelAnswer, Column, EngineFailure, LoadEnd, NoAnswer, Page, PageLimits, PageRead, Progress,
    ResultTypes, RunDecision, StatementAccess, StatementApi, StatementEngine, Submission,
    Submitted, TableLoad, Target, load_page, load_place, run_load,
};
use krishiv_platform_computes::statements::{
    MEMBER_LOST, NOT_RUN, OUTCOME_UNKNOWN, Owner, Sqlstate,
};
use krishiv_platform_engine_client::SessionMode;
use krishiv_platform_engine_client::load::{
    self, ColumnType, Format, LoadColumn, LoadPlan, LoadStep, Misfit, Source, TableName,
};
use krishiv_platform_store::queue::housekeeping::BoxFuture;
use krishiv_platform_testkit::{ManualClock, TestDb};
use krishiv_platform_types::{ApiError, ErrorCode};
use serde_json::json;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

const CLEAR: Outside = Outside {
    plan: false,
    spending_cap: false,
    quota: false,
    org_certificate_issued: true,
    in_operations_workspace: false,
};

/// Long enough for a load that ends by itself, on a loaded host too.
const AMPLE: Duration = Duration::from_secs(20);

#[derive(Default)]
struct Script {
    /// The submit's answer; `None` is no answer.
    submit: Option<Submitted>,
    /// The looks' answers in order (`None` is no answer); the last one stays.
    progress: VecDeque<Option<Progress>>,
    cancel: Option<CancelAnswer>,
    loads: Vec<(Target, LoadPlan)>,
    cancelled: usize,
    released: usize,
}

struct Engine(Mutex<Script>);

impl Engine {
    fn script(&self) -> std::sync::MutexGuard<'_, Script> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

impl StatementEngine for Engine {
    fn takes_writes<'a>(&'a self, _: &'a Target) -> BoxFuture<'a, Result<bool, NoAnswer>> {
        Box::pin(async { Ok(false) })
    }

    fn submit<'a>(&'a self, _: &'a Submission) -> BoxFuture<'a, Result<Submitted, NoAnswer>> {
        Box::pin(async { Err(NoAnswer("no text is sent here".into())) })
    }

    fn submit_load<'a>(
        &'a self,
        target: &'a Target,
        plan: LoadPlan,
    ) -> BoxFuture<'a, Result<Submitted, NoAnswer>> {
        Box::pin(async move {
            let mut script = self.script();
            script.loads.push((target.clone(), plan));
            script.submit.clone().ok_or_else(|| NoAnswer("down".into()))
        })
    }

    fn progress<'a>(
        &'a self,
        _: &'a Target,
        _: Duration,
    ) -> BoxFuture<'a, Result<Progress, NoAnswer>> {
        Box::pin(async move {
            let mut script = self.script();
            let next = if script.progress.len() > 1 {
                script.progress.pop_front()
            } else {
                script.progress.front().cloned()
            };
            next.flatten().ok_or_else(|| NoAnswer("down".into()))
        })
    }

    fn page<'a>(
        &'a self,
        _: &'a Target,
        _: Option<&'a str>,
        _: Option<&'a ResultTypes>,
        _: PageLimits,
    ) -> BoxFuture<'a, Result<PageRead, NoAnswer>> {
        Box::pin(async {
            Ok(PageRead::Page(Page {
                columns: vec![Column {
                    name: "n".to_owned(),
                    type_name: "bigint".to_owned(),
                    nullable: true,
                }],
                rows: vec![vec![json!("7")]],
                next_cursor: None,
                oversized_row: false,
                types: None,
            }))
        })
    }

    fn release<'a>(&'a self, _: &'a Target) -> BoxFuture<'a, ()> {
        Box::pin(async move { self.script().released += 1 })
    }

    fn cancel<'a>(&'a self, _: &'a Target) -> BoxFuture<'a, Result<CancelAnswer, NoAnswer>> {
        Box::pin(async move {
            let mut script = self.script();
            script.cancelled += 1;
            script.cancel.ok_or_else(|| NoAnswer("down".into()))
        })
    }
}

/// The runner is given a decided load: it asks nothing here.
struct Unasked;

impl StatementAccess for Unasked {
    fn name_key(&self, name: &str) -> String {
        name.to_owned()
    }

    fn run<'a>(
        &'a self,
        _caller: &'a krishiv_platform_api::Caller,
        _recorder: &'a Recorder,
        _workspace_id: Uuid,
        _compute_id: Uuid,
    ) -> BoxFuture<'a, Result<RunDecision, ApiError>> {
        Box::pin(async { Err(ApiError::not_found()) })
    }

    fn record_hidden<'a>(
        &'a self,
        _caller: &'a krishiv_platform_api::Caller,
        _recorder: &'a Recorder,
        _workspace_id: Uuid,
        _compute_id: Uuid,
    ) -> BoxFuture<'a, Result<(), ApiError>> {
        Box::pin(async { Err(ApiError::not_found()) })
    }

    fn outside<'a>(
        &'a self,
        _caller: &'a krishiv_platform_api::Caller,
    ) -> BoxFuture<'a, Result<Outside, ApiError>> {
        Box::pin(async { Err(ApiError::not_found()) })
    }
}

/// Answers every caller's `RUN` with `decision` and keeps the computes whose refusal it was asked to record.
struct Decides {
    decision: RunDecision,
    recording: Result<(), ApiError>,
    recorded: Mutex<Vec<(Uuid, Uuid)>>,
}

impl StatementAccess for Decides {
    fn name_key(&self, name: &str) -> String {
        name.to_lowercase()
    }

    fn run<'a>(
        &'a self,
        _caller: &'a Caller,
        _recorder: &'a Recorder,
        _workspace_id: Uuid,
        _compute_id: Uuid,
    ) -> BoxFuture<'a, Result<RunDecision, ApiError>> {
        Box::pin(async { Ok(self.decision.clone()) })
    }

    fn record_hidden<'a>(
        &'a self,
        _caller: &'a Caller,
        _recorder: &'a Recorder,
        workspace_id: Uuid,
        compute_id: Uuid,
    ) -> BoxFuture<'a, Result<(), ApiError>> {
        Box::pin(async move {
            self.recorded
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push((workspace_id, compute_id));
            self.recording.clone()
        })
    }

    fn outside<'a>(&'a self, _caller: &'a Caller) -> BoxFuture<'a, Result<Outside, ApiError>> {
        Box::pin(async { Ok(CLEAR) })
    }
}

struct World {
    db: TestDb,
    key: ComputeKey,
    api: StatementApi,
    engine: Arc<Engine>,
    owner: Owner,
}

/// A row as its end left it.
type Row = (String, Option<String>, Option<Uuid>);

impl World {
    /// A stopped compute and an engine that takes the load and answers `progress`.
    async fn new(label: &str, progress: Vec<Option<Progress>>) -> Result<Self, Box<dyn Error>> {
        let db = TestDb::new().await?;
        let key = compute(&db, label).await?;
        let engine = Arc::new(Engine(Mutex::new(Script {
            submit: Some(Submitted::Accepted {
                engine_handle: Some("h1".to_owned()),
            }),
            cancel: Some(CancelAnswer::Cancelled),
            progress: progress.into(),
            ..Script::default()
        })));
        let clock = Arc::new(ManualClock::at(Timestamp::from_microsecond(
            Timestamp::now().as_microsecond(),
        )?));
        let mut api = StatementApi::new(db.store.clone(), Arc::new(Unasked), engine.clone(), clock);
        api.start_poll = Duration::from_millis(20);
        api.row_poll = Duration::from_millis(20);
        let owner = Owner {
            org_id: key.org_id,
            workspace_id: key.workspace_id,
            principal: Uuid::new_v4(),
        };
        Ok(Self {
            db,
            key,
            api,
            engine,
            owner,
        })
    }

    /// With a member that takes sessions.
    async fn serving(label: &str, progress: Vec<Option<Progress>>) -> Result<Self, Box<dyn Error>> {
        let w = Self::new(label, progress).await?;
        w.member().await?;
        Ok(w)
    }

    async fn member(&self) -> TestResult {
        let mut tx = self
            .db
            .store
            .workspace(self.key.org_id, self.key.workspace_id)
            .await?;
        sqlx::query(
            "INSERT INTO compute_members (org_id, workspace_id, id, compute_id, size, state, start_cause, \
                                          accepts_new, address) \
             VALUES ($1, $2, $3, $4, 'small', 'running', 'start', true, '127.0.0.1:15003')",
        )
        .bind(self.key.org_id)
        .bind(self.key.workspace_id)
        .bind(Uuid::now_v7())
        .bind(self.key.compute_id)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    fn load(&self, plan: LoadPlan) -> TableLoad {
        TableLoad {
            owner: self.owner,
            compute_id: self.key.compute_id,
            id: Uuid::now_v7(),
            outside: CLEAR,
            plan,
            request_hash: [7; 32],
            start_time: AMPLE,
            time: AMPLE,
        }
    }

    async fn append(&self) -> Result<LoadEnd, Box<dyn Error>> {
        Ok(run_load(&self.api, self.load(append()?)).await)
    }

    async fn row(&self) -> Result<Row, Box<dyn Error>> {
        let mut tx = self
            .db
            .store
            .workspace(self.key.org_id, self.key.workspace_id)
            .await?;
        Ok(sqlx::query_as(
            "SELECT state, error_class, member_id FROM console_statements WHERE origin = 'load'",
        )
        .fetch_one(&mut *tx)
        .await?)
    }

    /// The row's state and class, and how often the engine was asked to load, to cancel and to release.
    async fn seen(&self) -> Result<(String, Option<String>, [usize; 3]), Box<dyn Error>> {
        let (state, class, _) = self.row().await?;
        let script = self.engine.script();
        let asked = [script.loads.len(), script.cancelled, script.released];
        Ok((state, class, asked))
    }

    /// Sets the state of the compute's members.
    async fn members_are(&self, state: &str) -> TestResult {
        let mut tx = self
            .db
            .store
            .workspace(self.key.org_id, self.key.workspace_id)
            .await?;
        sqlx::query(
            "UPDATE compute_members SET state = $1, accepts_new = false, address = NULL \
             WHERE compute_id = $2",
        )
        .bind(state)
        .bind(self.key.compute_id)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }
}

fn source() -> Source {
    Source {
        path: "/data/.load/f.parquet".to_owned(),
        format: Format::Parquet,
    }
}

fn append() -> Result<LoadPlan, Box<dyn Error>> {
    let columns = [LoadColumn {
        name: "n".to_owned(),
        column_type: ColumnType::BigInt,
        misfit: Misfit::Fail,
    }];
    let table = TableName {
        catalog: "main".to_owned(),
        schema: "s".to_owned(),
        table: "t".to_owned(),
    };
    load::append(&source(), &columns, &table, "key").ok_or_else(|| "no plan".into())
}

const DONE: Option<Progress> = Some(Progress::Succeeded { row_count: Some(3) });

fn class(name: &str) -> Option<String> {
    Some(name.to_owned())
}

#[tokio::test]
async fn an_append_runs_once_to_its_end_and_its_session_is_released() -> TestResult {
    let w = World::serving("load1", vec![Some(Progress::Running), None, DONE]).await?;
    let load = w.load(append()?);
    let id = load.id;
    let end = run_load(&w.api, load).await;
    assert!(
        matches!(end, LoadEnd::Succeeded { rows: Some(3) }),
        "{end:?}"
    );
    assert_eq!(w.seen().await?, ("succeeded".to_owned(), None, [1, 0, 1]));
    {
        let script = w.engine.script();
        let (target, plan) = script.loads.first().ok_or("nothing submitted")?;
        assert_eq!(target.mode, SessionMode::Load(LoadStep::Append));
        assert_eq!(target.principal, w.owner.principal);
        assert!(*plan == append()?);
    }
    // The rows of a load that writes are nobody's to read, and neither is another person's.
    let refused = load_page(&w.api, &w.owner, id, None).await.err();
    assert_eq!(refused.map(|e| e.0.code()), Some(ErrorCode::NotFound));
    Ok(())
}

#[tokio::test]
async fn a_previews_rows_are_kept_for_its_person_only() -> TestResult {
    let w = World::serving("load2", vec![DONE]).await?;
    let load = w.load(load::preview(&source(), 1_000));
    let id = load.id;
    let end = run_load(&w.api, load).await;
    assert!(matches!(end, LoadEnd::Succeeded { .. }), "{end:?}");
    assert_eq!(w.seen().await?, ("succeeded".to_owned(), None, [1, 0, 0]));
    let page = load_page(&w.api, &w.owner, id, Some(String::new()))
        .await
        .map_err(|e| format!("{:?}", e.0))?;
    assert_eq!(serde_json::to_value(&page)?["rows"], json!([["7"]]));
    let new = Uuid::new_v4();
    for other in [
        Owner {
            principal: new,
            ..w.owner
        },
        Owner {
            workspace_id: new,
            ..w.owner
        },
        Owner {
            org_id: new,
            ..w.owner
        },
    ] {
        let refused = load_page(&w.api, &other, id, None).await.err();
        assert_eq!(refused.map(|e| e.0.code()), Some(ErrorCode::NotFound));
    }
    let long = load_page(&w.api, &w.owner, id, Some("x".repeat(1 << 16))).await;
    assert!(long.is_err());
    Ok(())
}

#[tokio::test]
async fn a_load_the_engine_refuses_or_fails_ends_with_its_class() -> TestResult {
    let w = World::serving("load3", vec![DONE]).await?;
    w.engine.script().submit = Some(Submitted::Refused(failure("REFUSED")));
    let end = w.append().await?;
    assert!(
        matches!(&end, LoadEnd::Failed(f) if f.class == "REFUSED"),
        "{end:?}"
    );
    assert_eq!(
        w.seen().await?,
        ("failed".to_owned(), class("REFUSED"), [1, 0, 1])
    );

    let w = World::serving("load4", vec![Some(Progress::Failed(failure("CAST")))]).await?;
    let end = w.append().await?;
    assert!(
        matches!(&end, LoadEnd::Failed(f) if f.class == "CAST"),
        "{end:?}"
    );
    assert_eq!(
        w.seen().await?,
        ("failed".to_owned(), class("CAST"), [1, 0, 1])
    );
    Ok(())
}

#[tokio::test]
async fn a_submit_without_an_answer_is_cancelled_and_never_sent_again() -> TestResult {
    let w = World::serving("load5", vec![Some(Progress::Cancelled)]).await?;
    w.engine.script().submit = None;
    let end = w.append().await?;
    assert!(
        matches!(end, LoadEnd::Unknown { over: true, .. }),
        "{end:?}"
    );
    assert_eq!(w.seen().await?, ("cancelled".to_owned(), None, [1, 1, 1]));

    // The engine had it after all, and it wrote.
    let w = World::serving("load6", vec![DONE]).await?;
    w.engine.script().submit = Some(Submitted::Abandoned);
    let end = w.append().await?;
    assert!(matches!(end, LoadEnd::Succeeded { .. }), "{end:?}");
    assert_eq!(w.seen().await?, ("succeeded".to_owned(), None, [1, 1, 1]));
    Ok(())
}

#[tokio::test]
async fn a_load_the_engine_does_not_know_may_have_written() -> TestResult {
    let w = World::serving("load7", vec![Some(Progress::Unknown)]).await?;
    let end = w.append().await?;
    assert!(
        matches!(end, LoadEnd::Unknown { over: false, .. }),
        "{end:?}"
    );
    assert_eq!(
        w.seen().await?,
        ("failed".to_owned(), class(OUTCOME_UNKNOWN), [1, 0, 1])
    );
    Ok(())
}

#[tokio::test]
async fn a_load_whose_member_is_gone_is_over_and_may_have_written() -> TestResult {
    let w = World::serving("load8", vec![None]).await?;
    let (end, stopped) = tokio::join!(w.append(), async {
        while w.engine.script().loads.is_empty() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        w.members_are("failed").await
    });
    stopped?;
    let end = end?;
    assert!(
        matches!(end, LoadEnd::Unknown { over: true, .. }),
        "{end:?}"
    );
    let (state, error, _) = w.seen().await?;
    assert_eq!((state.as_str(), error), ("failed", class(MEMBER_LOST)));
    Ok(())
}

#[tokio::test]
async fn a_load_past_its_time_is_cancelled() -> TestResult {
    let w = World::serving(
        "load9",
        vec![Some(Progress::Running), Some(Progress::Cancelled)],
    )
    .await?;
    let mut load = w.load(append()?);
    load.time = Duration::from_millis(1);
    let end = run_load(&w.api, load).await;
    assert!(
        matches!(end, LoadEnd::Unknown { over: true, .. }),
        "{end:?}"
    );
    assert_eq!(w.seen().await?, ("cancelled".to_owned(), None, [1, 1, 1]));
    Ok(())
}

#[tokio::test]
async fn a_load_that_cannot_start_or_waits_too_long_did_not_run() -> TestResult {
    let w = World::new("load10", vec![DONE]).await?;
    let mut load = w.load(append()?);
    load.start_time = Duration::from_millis(50);
    let end = run_load(&w.api, load).await;
    assert!(matches!(end, LoadEnd::NotRun(_)), "{end:?}");
    let (state, _, asked) = w.seen().await?;
    assert_ne!(state, "pending");
    assert_eq!(asked, [0, 0, 0]);

    let w = World::new("load11", vec![DONE]).await?;
    let mut load = w.load(append()?);
    load.outside.spending_cap = true;
    let end = run_load(&w.api, load).await;
    assert!(matches!(end, LoadEnd::NotRun(_)), "{end:?}");
    let (state, error, asked) = w.seen().await?;
    assert_eq!((state.as_str(), asked), ("failed", [0, 0, 0]));
    assert_ne!(error, class(NOT_RUN));
    Ok(())
}

#[tokio::test]
async fn a_second_run_of_one_load_submits_nothing() -> TestResult {
    let w = World::serving("load12", vec![DONE]).await?;
    let first = w.load(append()?);
    let again = TableLoad {
        id: first.id,
        ..w.load(append()?)
    };
    let end = run_load(&w.api, first).await;
    assert!(matches!(end, LoadEnd::Succeeded { .. }), "{end:?}");
    let end = run_load(&w.api, again).await;
    assert!(
        matches!(end, LoadEnd::Unknown { over: false, .. }),
        "{end:?}"
    );
    assert_eq!(w.engine.script().loads.len(), 1);
    Ok(())
}

/// An organization with one workspace and one stopped compute named `etl` with its claim row.
/// The place of a load on the compute named `name` when the access answers `decision`: the answer's status, and
/// how often the refusal of the compute was recorded.
async fn placed(
    w: &World,
    name: &str,
    decision: RunDecision,
    recording: Result<(), ApiError>,
) -> Result<(u16, usize), Box<dyn Error>> {
    let access = Arc::new(Decides {
        decision,
        recording,
        recorded: Mutex::default(),
    });
    let clock = Arc::new(ManualClock::at(Timestamp::now()));
    let api = StatementApi::new(w.db.store.clone(), access.clone(), w.engine.clone(), clock);
    let caller = Caller {
        org_id: w.key.org_id,
        principal_id: w.owner.principal,
    };
    let place = load_place(
        &api,
        &caller,
        &Recorder::default(),
        w.key.workspace_id,
        name,
    )
    .await;
    let recorded = access
        .recorded
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    let this = (w.key.workspace_id, w.key.compute_id);
    assert!(recorded.iter().all(|r| *r == this), "{recorded:?}");
    let status = match place {
        Ok(place) => {
            assert_eq!(place.compute_id, w.key.compute_id);
            200
        }
        Err(refused) => refused.0.status(),
    };
    Ok((status, recorded.len()))
}

#[tokio::test]
async fn a_hidden_computes_refusal_is_recorded_before_the_answer() -> TestResult {
    let w = World::new("lhidden", vec![]).await?;
    let hidden = placed(&w, "ETL", RunDecision::Hidden, Ok(())).await?;
    assert_eq!(hidden, (404, 1));
    let down = ApiError::new(ErrorCode::Unavailable, "down");
    let unrecorded = placed(&w, "ETL", RunDecision::Hidden, Err(down)).await?;
    assert_eq!(unrecorded, (503, 1));

    // The access records a denial itself, and a name that no compute has refuses nothing.
    let denied = RunDecision::Denied { chain: json!([]) };
    assert_eq!(placed(&w, "ETL", denied, Ok(())).await?, (403, 0));
    let absent = placed(&w, "none", RunDecision::Hidden, Ok(())).await?;
    assert_eq!(absent, (404, 0));
    let allowed = RunDecision::Allowed { may_write: true };
    assert_eq!(placed(&w, "ETL", allowed, Ok(())).await?, (200, 0));
    Ok(())
}

async fn compute(db: &TestDb, label: &str) -> Result<ComputeKey, Box<dyn Error>> {
    let (org, ws, id) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    let mut tx = db.store.organization(org).await?;
    sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, 'o', 'o')")
        .bind(org)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO endpoint_labels (region, label) VALUES ('local', $1)")
        .bind(label)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region) \
         VALUES ($1, $2, 'w', 'w', $3, 'local')",
    )
    .bind(org)
    .bind(ws)
    .bind(label)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    let mut tx = db.store.workspace(org, ws).await?;
    sqlx::query(
        "INSERT INTO computes (org_id, workspace_id, id, name, name_key, endpoint_label, kind, size, profile, backend, \
         spark_version, owner_principal, created_by) \
         VALUES ($1, $2, $3, 'ETL', 'etl', 'abcdefghijklmnopqrstuvwxyz', 'shared', 'small', 'sql', 'local', '4.1', \
         $4, $4)",
    )
    .bind(org)
    .bind(ws)
    .bind(id)
    .bind(Uuid::new_v4())
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO compute_claims (org_id, workspace_id, compute_id) VALUES ($1, $2, $3)",
    )
    .bind(org)
    .bind(ws)
    .bind(id)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(ComputeKey {
        org_id: org,
        workspace_id: ws,
        compute_id: id,
    })
}

fn failure(class: &str) -> EngineFailure {
    EngineFailure {
        class: class.to_owned(),
        sqlstate: Sqlstate::new("42703"),
        start: None,
        stop: None,
        message: "refused".to_owned(),
    }
}
