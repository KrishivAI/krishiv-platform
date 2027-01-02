// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! A table load's statement against a migrated Postgres and a scripted engine: it is submitted at most once, each
//! end says whether something may have been written, and only a preview's rows are kept and read.

use std::collections::VecDeque;
use std::error::Error;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use jiff::Timestamp;
use krishiv_platform_api::audited::Recorder;
use krishiv_platform_api::{CallerSession, CallerToken};
use krishiv_platform_computes::claims::ComputeKey;
use krishiv_platform_computes::start::Outside;
use krishiv_platform_computes::statement_api::{
    ActAs, CancelAnswer, Column, EngineFailure, LoadEnd, NoAnswer, Page, PageLimits, PageRead,
    Progress, RefusalRecord, RefusedAgain, RestsOn, ResultTypes, RunDecision, StatementAccess,
    StatementApi, StatementEngine, Submission, Submitted, TableLoad, Target, load_page, run_load,
};
use krishiv_platform_computes::statements::{
    MEMBER_LOST, NOT_RUN, OUTCOME_UNKNOWN, Owner, RUN_REFUSED, Sqlstate, WRITE_REFUSED,
};
use krishiv_platform_engine_client::SessionMode;
use krishiv_platform_engine_client::load::{
    self, ColumnType, Format, LoadColumn, LoadPlan, LoadStep, Misfit, Source, TableName,
};
use krishiv_platform_store::queue::housekeeping::BoxFuture;
use krishiv_platform_store::rights_session;
use krishiv_platform_testkit::{ManualClock, TestDb};
use krishiv_platform_types::{ApiError, ErrorCode, PlatformId as _, TokenId};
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
                arrow: Vec::new(),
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

/// The runner is given a decided load, so it only asks again, once a member serves: for this.
struct Access {
    decision: Mutex<RunDecision>,
    rests: Rests,
    /// The refusals recorded beside the decision's own.
    recorded: Mutex<Vec<&'static str>>,
}

fn held<T>(of: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    of.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// What a request rested on, and whether it still holds: the answer when it ended, and each time it was asked.
#[derive(Default)]
struct Rests {
    ended: Mutex<Option<ErrorCode>>,
    asked: Mutex<Vec<(RestsOn, RefusalRecord)>>,
}

impl Rests {
    fn still(&self, rests: &RestsOn, record: RefusalRecord) -> Option<RefusedAgain> {
        held(&self.asked).push((rests.clone(), record));
        held(&self.ended).map(|code| RefusedAgain {
            answer: ApiError::new(code, "ended"),
            reason: "ended",
            chain: None,
        })
    }
}

impl Access {
    fn now(&self, decision: RunDecision) {
        *held(&self.decision) = decision;
    }
}

impl StatementAccess for Access {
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

    fn run_again<'a>(
        &'a self,
        _owner: &'a Owner,
        _compute_id: Uuid,
        _record: RefusalRecord,
    ) -> BoxFuture<'a, Result<RunDecision, ApiError>> {
        let decision = held(&self.decision).clone();
        Box::pin(async move { Ok(decision) })
    }

    fn still_rests<'a>(
        &'a self,
        _owner: &'a Owner,
        _compute_id: Uuid,
        rests: &'a RestsOn,
        record: RefusalRecord,
    ) -> BoxFuture<'a, Result<Option<RefusedAgain>, ApiError>> {
        let ended = self.rests.still(rests, record);
        Box::pin(async move { Ok(ended) })
    }

    fn record_refusal<'a>(
        &'a self,
        _owner: &'a Owner,
        _compute_id: Uuid,
        reason: &'static str,
        _chain: Option<&'a serde_json::Value>,
    ) -> BoxFuture<'a, Result<(), ApiError>> {
        held(&self.recorded).push(reason);
        Box::pin(async { Ok(()) })
    }

    fn outside(&self, _org_id: Uuid) -> BoxFuture<'_, Result<Outside, ApiError>> {
        Box::pin(async { Err(ApiError::not_found()) })
    }
}

struct World {
    db: TestDb,
    key: ComputeKey,
    api: StatementApi,
    engine: Arc<Engine>,
    access: Arc<Access>,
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
        let access = Arc::new(Access {
            decision: Mutex::new(RunDecision::Allowed { may_write: true }),
            rests: Rests::default(),
            recorded: Mutex::default(),
        });
        let mut api = StatementApi::new(db.store.clone(), access.clone(), engine.clone(), clock);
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
            access,
            owner,
        })
    }

    /// A right of someone in the workspace changes, as every writer of grants and roles raises this.
    async fn rights_change(&self) -> TestResult {
        let mut admin = self.db.connect_admin().await?;
        sqlx::query(
            "INSERT INTO workspace_permission_versions (org_id, workspace_id, version) VALUES ($1, $2, 1) \
             ON CONFLICT (org_id, workspace_id) DO UPDATE SET version = workspace_permission_versions.version + 1",
        )
        .bind(self.key.org_id)
        .bind(self.key.workspace_id)
        .execute(&mut admin)
        .await?;
        Ok(())
    }

    /// With a member that takes sessions.
    async fn serving(label: &str, progress: Vec<Option<Progress>>) -> Result<Self, Box<dyn Error>> {
        let w = Self::new(label, progress).await?;
        w.member().await?;
        Ok(w)
    }

    /// The compute should run: its start got its slot.
    async fn starting(&self) -> TestResult {
        let mut tx = self
            .db
            .store
            .workspace(self.key.org_id, self.key.workspace_id)
            .await?;
        sqlx::query("UPDATE computes SET desired_state = 'running' WHERE id = $1")
            .bind(self.key.compute_id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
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
            rests: RestsOn::default(),
        }
    }

    async fn append(&self) -> Result<LoadEnd, Box<dyn Error>> {
        Ok(run_load(&self.api, self.load(append()?)).await)
    }

    /// The session the row names.
    async fn session(&self) -> Result<Uuid, Box<dyn Error>> {
        let mut tx = self
            .db
            .store
            .workspace(self.key.org_id, self.key.workspace_id)
            .await?;
        Ok(
            sqlx::query_scalar("SELECT session_id FROM console_statements WHERE origin = 'load'")
                .fetch_one(&mut *tx)
                .await?,
        )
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
        assert_eq!(target.act_as, None);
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
        tokio::time::timeout(Duration::from_secs(30), async {
            while w.engine.script().loads.is_empty() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .map_err(|_| "the load never reached the engine")?;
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

/// Runs `load` on a stopped compute; once its row is there, `meanwhile` happens and then a member serves.
async fn after_a_wait(
    w: &World,
    load: TableLoad,
    meanwhile: impl Future<Output = TestResult>,
) -> Result<LoadEnd, Box<dyn Error>> {
    let serve = async {
        for _ in 0..500 {
            if w.row().await.is_ok() {
                meanwhile.await?;
                w.starting().await?;
                return w.member().await;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        Err("no row".into())
    };
    let (end, served) = tokio::join!(run_load(&w.api, load), serve);
    served?;
    Ok(end)
}

/// What the person may do is read again once a member serves. An append needs the right to write, a preview only `RUN`.
#[tokio::test]
async fn a_load_that_may_not_go_on_when_the_compute_serves_did_not_run() -> TestResult {
    let denied = || RunDecision::Denied { chain: json!([]) };
    let read_only = || RunDecision::Allowed { may_write: false };
    let preview = || load::preview(&source(), 1_000);
    for (label, plan, decision, refused) in [
        ("load20", append()?, denied(), Some(RUN_REFUSED)),
        ("load21", append()?, RunDecision::Hidden, Some(RUN_REFUSED)),
        ("load22", append()?, read_only(), Some(WRITE_REFUSED)),
        ("load23", preview(), denied(), Some(RUN_REFUSED)),
        ("load24", preview(), read_only(), None),
    ] {
        let w = World::new(label, vec![DONE]).await?;
        let taken = async {
            w.access.now(decision);
            Ok(())
        };
        let end = after_a_wait(&w, w.load(plan), taken).await?;
        let (state, error, member) = w.row().await?;
        let loads = usize::from(refused.is_none());
        assert_eq!(w.engine.script().loads.len(), loads, "{label}");
        // The decision records a refused run itself. That the run may not write is no refused run: the load's own
        // record says it, from the code.
        assert!(held(&w.access.recorded).is_empty(), "{label}");
        if refused == Some(WRITE_REFUSED) {
            let code = match &end {
                LoadEnd::NotRun(error) => Some(error.code()),
                _ => None,
            };
            assert_eq!(code, Some(ErrorCode::PermissionDenied), "{label}");
        }
        if let Some(refused) = refused {
            assert!(matches!(end, LoadEnd::NotRun(_)), "{label}: {end:?}");
            assert_eq!(
                (state.as_str(), error, member),
                ("failed", class(refused), None),
                "{label}"
            );
        } else {
            assert!(matches!(end, LoadEnd::Succeeded { .. }), "{label}: {end:?}");
        }
    }
    Ok(())
}

/// A right that changed during the wait gives the load's session another mark than the row was written with.
#[tokio::test]
async fn a_load_that_waited_is_submitted_with_the_rights_of_that_time() -> TestResult {
    for (label, change) in [("load25", false), ("load26", true)] {
        let w = World::new(label, vec![DONE]).await?;
        let first = Mutex::new(Uuid::nil());
        let meanwhile = async {
            let session = w.session().await?;
            *first
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = session;
            if change {
                w.rights_change().await?;
            }
            Ok(())
        };
        let end = after_a_wait(&w, w.load(append()?), meanwhile).await?;
        assert!(matches!(end, LoadEnd::Succeeded { .. }), "{label}: {end:?}");
        let before = *first
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let stored = w.session().await?;
        let script = w.engine.script();
        let sent: Vec<_> = script.loads.iter().map(|(t, _)| t.session_id).collect();
        assert_eq!(sent, [stored], "{label}");
        let marks = [before, stored].map(rights_session::mark);
        assert!(marks.iter().all(Option::is_some), "{label}");
        assert_eq!(marks[0] != marks[1], change, "{label}");
    }
    Ok(())
}

/// What the load rests on is read again too: when the token or the right to read the volume ended, nothing is sent.
#[tokio::test]
async fn a_load_whose_token_or_volume_ended_while_it_waited_did_not_run() -> TestResult {
    for (label, ended) in [("load27", Some(ErrorCode::NotFound)), ("load28", None)] {
        let w = World::new(label, vec![DONE]).await?;
        let rests = RestsOn {
            token: Some(CallerToken(TokenId::from_uuid(Uuid::from_u128(5)))),
            volume: Some(Uuid::from_u128(6)),
            session: Some(CallerSession(Uuid::from_u128(7))),
            ..RestsOn::default()
        };
        let load = TableLoad {
            rests: rests.clone(),
            ..w.load(append()?)
        };
        let meanwhile = async {
            *held(&w.access.rests.ended) = ended;
            Ok(())
        };
        let end = after_a_wait(&w, load, meanwhile).await?;
        assert_eq!(
            *held(&w.access.rests.asked),
            [(rests, RefusalRecord::Decision)],
            "{label}"
        );
        if ended.is_none() {
            assert!(matches!(end, LoadEnd::Succeeded { .. }), "{end:?}");
            continue;
        }
        assert!(!matches!(end, LoadEnd::Succeeded { .. }), "{end:?}");
        assert!(w.engine.script().loads.is_empty());
        let (state, stored, member) = w.row().await?;
        assert_eq!(
            (state.as_str(), stored, member),
            ("failed", class(RUN_REFUSED), None)
        );
    }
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

/// On a member whose catalogs act for the statement (C-6), a load is sent as its own row: the listener finds the
/// load's write scope by that id, and the assertion's `iat` is the time the row holds.
#[tokio::test]
async fn a_load_acts_as_its_own_row_on_a_member_that_takes_statements() -> TestResult {
    let w = World::serving("load13", vec![DONE]).await?;
    let mut tx =
        w.db.store
            .workspace(w.key.org_id, w.key.workspace_id)
            .await?;
    sqlx::query("UPDATE compute_members SET act_as_path = 'statement' WHERE compute_id = $1")
        .bind(w.key.compute_id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    let load = w.load(append()?);
    let id = load.id;
    let end = run_load(&w.api, load).await;
    assert!(matches!(end, LoadEnd::Succeeded { .. }), "{end:?}");
    let mut tx =
        w.db.store
            .workspace(w.key.org_id, w.key.workspace_id)
            .await?;
    let created: i64 = sqlx::query_scalar(
        "SELECT (extract(epoch FROM created_at) * 1000000)::bigint FROM console_statements WHERE id = $1",
    )
    .bind(id)
    .fetch_one(&mut *tx)
    .await?;
    let script = w.engine.script();
    let (target, _) = script.loads.first().ok_or("nothing submitted")?;
    let row = ActAs::on(true, id, Timestamp::from_microsecond(created)?);
    assert!(row.is_some());
    assert_eq!(target.act_as, row);
    Ok(())
}

/// An organization with one workspace and one stopped compute named `etl` with its claim row.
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
