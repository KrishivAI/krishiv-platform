// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Deploys over a real store, with an engine and a catalog that answer what a test tells them: the plan, the five
//! steps, what the sweeper makes of a deploy that stopped after each of them, and who may do what.

#[expect(
    dead_code,
    reason = "tests/pipelines.rs uses the helpers this file does not"
)]
mod common;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use axum::Router;
use axum::http::StatusCode;
use common::{ALL, Answer, Fallible, Setup, Workspace, app, get, pipelines, send, send_with};
use jiff::Timestamp;
use krishiv_platform_api::Caller;
use krishiv_platform_api::idempotency::Idempotency;
use krishiv_platform_pipelines::pipelines::MANAGED_BY_PROJECT;
use krishiv_platform_pipelines::project::Files;
use krishiv_platform_pipelines::seams::{
    DatasetClass, DatasetColumn, DatasetKind, Decision, DeployAsk, Deployed, DryRun, Engine,
    GRAPH_INVALID, GraphProblem, Member, SeamFuture, Source, Sources, Subject, Tables,
    graph_refused,
};
use krishiv_platform_pipelines::{
    CHECK_ACTION_UNSUPPORTED, DECISION_REQUIRED, DEPLOY_NOT_SENT, DEPLOY_RUNNING,
    DEPLOY_UNAVAILABLE, FLOW_UNSUPPORTED, NO_OPEN_DEPLOY, NOT_FOUND, PLAN_STALE, Swept,
    TARGET_EXISTS, USER_CODE_REQUIRES_OWNER, VERSION_DIVERGED,
};
use krishiv_platform_store::TenantTx;
use krishiv_platform_testkit::TestDb;
use krishiv_platform_types::clock::SystemClock;
use krishiv_platform_types::{ApiError, ErrorCode, PersonId, PipelineId, PlatformId as _};
use serde_json::{Value, json};
use tokio::sync::Semaphore;
use uuid::Uuid;

const FILTERED: &str = "KRISHIV_PIPELINE_SOURCE_FILTERED";
const NO_SOURCE: &str = "TABLE_OR_VIEW_NOT_FOUND";
const STOPPED_AFTER_BIND: &str = "UPDATE pipeline_versions SET state = 'pending', deploy_step = 3, \
     deploy_ended_at = NULL WHERE number = 1";

/// How the engine answers a deploy.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum Reply {
    #[default]
    Done,
    /// It refuses and changes nothing.
    Refuses,
    /// It deploys, and the answer is lost.
    Lost,
    /// It deploys a graph that is not the planned one.
    OtherGraph,
}

/// What the engine and the catalog hold.
#[derive(Default)]
struct World {
    engine_id: Uuid,
    live: Option<Deployed>,
    fingerprint: String,
    members: Vec<Member>,
    reply: Reply,
    asks: Vec<DeployAsk>,
    /// The class a source is refused with when the graph is read, and when the deploy holds its sources.
    unreadable: Option<&'static str>,
    filtered_later: bool,
    taken: Vec<String>,
    /// The name of a dataset whose table cannot be made.
    not_made: Option<String>,
    made: BTreeSet<String>,
    hidden: Vec<String>,
    /// Why the files make no graph.
    problems: Vec<GraphProblem>,
    /// The policy version of every source.
    policy: i64,
    /// What another client deploys right after the next dry run.
    moves_to: Option<Deployed>,
    /// Pipelines whose engine does not answer.
    unaskable: BTreeSet<Uuid>,
}

/// Holds a dry run until the test lets it go.
struct Gate {
    reached: Semaphore,
    go: Semaphore,
}

#[derive(Clone)]
struct Fake {
    world: Arc<Mutex<World>>,
    gate: Option<Arc<Gate>>,
}

impl Fake {
    /// An engine without the pipeline, and a graph of one new streaming table.
    fn new() -> Self {
        Self {
            world: Arc::new(Mutex::new(World {
                engine_id: Uuid::now_v7(),
                fingerprint: "g1".to_owned(),
                members: vec![member("orders", DatasetClass::Added)],
                policy: 3,
                ..World::default()
            })),
            gate: None,
        }
    }

    fn world(&self) -> MutexGuard<'_, World> {
        self.world.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn asked(&self) -> usize {
        self.world().asks.len()
    }

    fn setup(&self, holds: &'static [&'static str]) -> Setup {
        Setup {
            holds,
            deploys: Some((
                Arc::new(self.clone()),
                Arc::new(self.clone()),
                Arc::new(self.clone()),
            )),
            ..Setup::default()
        }
    }

    fn app(&self, db: &TestDb, caller: Caller, holds: &'static [&'static str]) -> Fallible<Router> {
        app(db, caller, self.setup(holds))
    }

    /// The engine's record of a `version` that was not deployed here.
    fn foreign(&self, version: u64) -> Deployed {
        Deployed {
            engine_pipeline_id: self.world().engine_id,
            version,
            fingerprint: "foreign".to_owned(),
            deploy_id: None,
        }
    }

    async fn sweep(&self, db: &TestDb) -> Fallible<Swept> {
        self.sweep_after(db, Duration::ZERO).await
    }

    async fn sweep_after(&self, db: &TestDb, idle: Duration) -> Fallible<Swept> {
        pipelines(db, &self.setup(&[]))
            .sweep(idle)
            .await
            .map_err(|e| format!("the sweep failed: {}", e.message()).into())
    }
}

fn member(name: &str, class: DatasetClass) -> Member {
    Member {
        name: name.to_owned(),
        kind: DatasetKind::StreamingTable,
        class,
        operators_match: true,
        reasons: Vec::new(),
        lints: Vec::new(),
        columns: vec![DatasetColumn {
            name: "id".to_owned(),
            data_type: json!("long"),
            doc: None,
        }],
        reads: vec!["main.raw.orders".to_owned()],
        user_code: false,
        check_actions: Vec::new(),
        auto_cdc: false,
        connections: Vec::new(),
    }
}

fn refusal(class: &str) -> ApiError {
    ApiError::new(ErrorCode::Conflict, "The catalog refused it.").with_class(class, None)
}

impl Engine for Fake {
    fn live<'a>(&'a self, subject: &'a Subject) -> SeamFuture<'a, Option<Deployed>> {
        Box::pin(async {
            let world = self.world();
            if world.unaskable.contains(&subject.pipeline_id) {
                return Err(ApiError::new(
                    ErrorCode::Internal,
                    "The engine does not answer.",
                ));
            }
            Ok(world.live.clone())
        })
    }

    fn dry_run<'a>(
        &'a self,
        _caller: &'a Caller,
        _subject: &'a Subject,
        _files: &'a Files,
    ) -> SeamFuture<'a, DryRun> {
        Box::pin(async {
            if let Some(gate) = &self.gate {
                gate.reached.add_permits(1);
                if let Ok(permit) = gate.go.acquire().await {
                    permit.forget();
                }
            }
            let mut world = self.world();
            if !world.problems.is_empty() {
                return Err(graph_refused(&world.problems));
            }
            let run = DryRun {
                graph: format!("graph-{}", world.fingerprint),
                fingerprint: world.fingerprint.clone(),
                compared_with: world.live.as_ref().map(|live| live.version),
                members: world.members.clone(),
            };
            if let Some(moved) = world.moves_to.take() {
                world.live = Some(moved);
            }
            Ok(run)
        })
    }

    fn deploy<'a>(&'a self, _subject: &'a Subject, ask: &'a DeployAsk) -> SeamFuture<'a, Deployed> {
        Box::pin(async {
            let mut world = self.world();
            world.asks.push(ask.clone());
            if world.reply == Reply::Refuses {
                return Err(refusal("ENGINE_REFUSED"));
            }
            let fingerprint = if world.reply == Reply::OtherGraph {
                "another".to_owned()
            } else {
                ask.fingerprint.clone()
            };
            let deployed = Deployed {
                engine_pipeline_id: world.engine_id,
                version: ask.parent.unwrap_or(0) + 1,
                fingerprint,
                deploy_id: Some(ask.deploy_id),
            };
            world.live = Some(deployed.clone());
            if world.reply == Reply::Lost {
                return Err(ApiError::new(ErrorCode::Internal, "The answer was lost."));
            }
            Ok(deployed)
        })
    }
}

impl Sources for Fake {
    fn resolve<'a>(
        &'a self,
        _tx: &'a mut TenantTx,
        _caller: &'a Caller,
        _subject: &'a Subject,
        run: &'a DryRun,
    ) -> SeamFuture<'a, Vec<Source>> {
        Box::pin(async {
            let (unreadable, policy) = {
                let world = self.world();
                (world.unreadable, world.policy)
            };
            if let Some(class) = unreadable {
                return Err(refusal(class));
            }
            Ok(run
                .members
                .iter()
                .flat_map(|member| {
                    member.reads.iter().map(|name| Source {
                        dataset: member.name.clone(),
                        table_id: None,
                        name: name.clone(),
                        path: Some(format!("s3://raw/{name}")),
                        policy_version: policy,
                    })
                })
                .collect())
        })
    }

    fn hold<'a>(
        &'a self,
        _tx: &'a mut TenantTx,
        _subject: &'a Subject,
        _sources: &'a [Source],
    ) -> SeamFuture<'a, ()> {
        Box::pin(async {
            if self.world().filtered_later {
                Err(refusal(FILTERED))
            } else {
                Ok(())
            }
        })
    }
}

impl Tables for Fake {
    fn taken<'a>(
        &'a self,
        _tx: &'a mut TenantTx,
        _subject: &'a Subject,
        _engine_pipeline_id: Option<Uuid>,
        names: &'a [String],
    ) -> SeamFuture<'a, Vec<String>> {
        Box::pin(async {
            let world = self.world();
            Ok(names
                .iter()
                .filter(|name| world.taken.contains(name))
                .cloned()
                .collect())
        })
    }

    fn visible<'a>(
        &'a self,
        _tx: &'a mut TenantTx,
        _caller: &'a Caller,
        _subject: &'a Subject,
        names: &'a [String],
    ) -> SeamFuture<'a, Vec<String>> {
        Box::pin(async {
            let world = self.world();
            Ok(names
                .iter()
                .filter(|name| !world.hidden.contains(name))
                .cloned()
                .collect())
        })
    }

    fn make<'a>(
        &'a self,
        _subject: &'a Subject,
        engine_pipeline_id: Uuid,
        member: &'a Member,
    ) -> SeamFuture<'a, Uuid> {
        Box::pin(async move {
            let mut world = self.world();
            assert_eq!(engine_pipeline_id, world.engine_id);
            if world.not_made.as_ref() == Some(&member.name) {
                return Err(refusal(TARGET_EXISTS));
            }
            world.made.insert(member.name.clone());
            Ok(Uuid::now_v7())
        })
    }
}

/// A pipeline, its owner's routes and the engine behind them.
struct Case {
    db: TestDb,
    place: Workspace,
    fake: Fake,
    owner: Router,
    id: String,
}

impl Case {
    async fn new() -> Fallible<Self> {
        Self::with(Fake::new()).await
    }

    async fn with(fake: Fake) -> Fallible<Self> {
        let db = TestDb::new().await?;
        let place = Workspace::make(&db, "w").await?;
        let owner = fake.app(&db, place.person(), &[])?;
        let made = send(
            &owner,
            "POST",
            &place.path(""),
            Some(&json!({ "name": "Orders" })),
        )
        .await?;
        assert_eq!(made.status, StatusCode::CREATED, "{}", made.body);
        let id = made.text("id")?;
        Ok(Self {
            db,
            place,
            fake,
            owner,
            id,
        })
    }

    fn at(&self, rest: &str) -> String {
        self.place.path(&format!("/{}{rest}", self.id))
    }

    async fn deploy(&self, body: &Value) -> Fallible<Answer> {
        send(&self.owner, "POST", &self.at(":deploy"), Some(body)).await
    }

    async fn resume(&self) -> Fallible<Answer> {
        send(&self.owner, "POST", &self.at(":resume-deploy"), None).await
    }

    async fn deployed(&self) -> Fallible {
        let answer = self.deploy(&json!({})).await?;
        assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
        assert_eq!(answer.text("state")?, "live");
        Ok(())
    }

    /// Each version's number and state, the oldest first.
    async fn states(&self) -> Fallible<Vec<String>> {
        self.place
            .texts(
                &self.db,
                "SELECT concat_ws(' ', number, state) FROM pipeline_versions ORDER BY number",
            )
            .await
    }

    async fn state_of(&self, number: usize) -> Fallible<String> {
        let states = self.states().await?;
        let line = states.get(number - 1).ok_or("no such version")?;
        Ok(line.split(' ').nth(1).unwrap_or_default().to_owned())
    }

    async fn step_errors(&self) -> Fallible<Vec<String>> {
        self.place
            .texts(
                &self.db,
                "SELECT step_error->>'class' FROM pipeline_versions \
                 WHERE step_error IS NOT NULL ORDER BY number",
            )
            .await
    }

    /// Two deploys, the second of the graph `fingerprint`, and then the rows as they were when the process of the
    /// second ended after `step`. The engine has what it would have at that step.
    async fn stopped_after(step: i16, fingerprint: &str) -> Fallible<Self> {
        let case = Self::new().await?;
        case.deployed().await?;
        let first = case.fake.world().live.clone();
        case.fake.world().fingerprint = fingerprint.to_owned();
        case.deployed().await?;
        if step < 2 {
            case.fake.world().live = first;
        }
        let mut tx = case
            .db
            .store
            .workspace(case.place.org, case.place.ws)
            .await?;
        sqlx::query(
            "UPDATE pipeline_versions SET state = 'pending', deploy_step = $1, deploy_ended_at = NULL, \
             engine_version = CASE WHEN $1 > 2 THEN engine_version END WHERE number = 2",
        )
        .bind(step)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "UPDATE pipeline_versions SET state = 'live', deploy_ended_at = NULL WHERE number = 1",
        )
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(case)
    }

    /// Changes rows of the workspace, as something outside the routes would.
    async fn change(&self, statement: &'static str) -> Fallible {
        let mut tx = self
            .db
            .store
            .workspace(self.place.org, self.place.ws)
            .await?;
        let done = sqlx::query(statement).execute(&mut *tx).await?;
        assert!(done.rows_affected() > 0, "changed nothing: {statement}");
        tx.commit().await?;
        Ok(())
    }

    /// One deploy, and then its row as it was when its process ended after step 3.
    async fn stopped_first_deploy(&self) -> Fallible {
        self.deployed().await?;
        self.change(STOPPED_AFTER_BIND).await
    }

    async fn engine_state(&self) -> Fallible<Vec<String>> {
        self.place
            .texts(
                &self.db,
                "SELECT coalesce(engine_state, 'none') FROM pipelines",
            )
            .await
    }

    /// The engine forgets which deploy its version came from, as after a restart.
    fn forget_deploy(&self) {
        if let Some(live) = &mut self.fake.world().live {
            live.deploy_id = None;
        }
    }
}

#[tokio::test]
async fn a_deploy_makes_the_version_live_with_its_tables_sources_and_audit_record() -> Fallible {
    let case = Case::new().await?;
    let plan = send(&case.owner, "POST", &case.at(":validate"), None).await?;
    assert_eq!(plan.status, StatusCode::OK, "{}", plan.body);
    assert_eq!(plan.body["datasets"][0]["name"], "orders");
    assert_eq!(plan.body["datasets"][0]["change"], "added");
    assert_eq!(case.fake.asked(), 0, "a check deploys nothing");

    let answer = case
        .deploy(&json!({ "fingerprint": plan.text("fingerprint")?, "reason": "first" }))
        .await?;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
    assert_eq!(answer.body["number"], 1);
    assert_eq!(answer.text("state")?, "live");
    assert_eq!(case.fake.asked(), 1);
    assert!(case.fake.world().made.contains("orders"));

    let sources = case
        .place
        .texts(
            &case.db,
            "SELECT concat_ws(' ', dataset_name, source_name, policy_version) FROM dataset_sources",
        )
        .await?;
    assert_eq!(sources, ["orders main.raw.orders 3"]);
    let engine = case
        .place
        .texts(&case.db, "SELECT engine_pipeline_id::text FROM pipelines")
        .await?;
    assert_eq!(engine, [case.fake.world().engine_id.to_string()]);
    let trail = case
        .place
        .texts(
            &case.db,
            "SELECT concat_ws(' ', action, outcome) FROM audit_records WHERE action = 'pipeline.deploy'",
        )
        .await?;
    assert_eq!(trail, ["pipeline.deploy allowed"]);
    Ok(())
}

#[tokio::test]
async fn an_installation_without_an_engine_says_so() -> Fallible {
    let case = Case::new().await?;
    let plain = app(
        &case.db,
        case.place.person(),
        Setup {
            holds: ALL,
            ..Setup::default()
        },
    )?;
    let answer = send(&plain, "POST", &case.at(":deploy"), Some(&json!({}))).await?;
    assert_eq!(answer.class(), DEPLOY_UNAVAILABLE, "{}", answer.body);
    assert_eq!(case.states().await?, ["1 saved"]);
    Ok(())
}

#[tokio::test]
async fn of_two_deploys_at_once_one_wins() -> Fallible {
    let gate = Arc::new(Gate {
        reached: Semaphore::new(0),
        go: Semaphore::new(0),
    });
    let mut fake = Fake::new();
    fake.gate = Some(gate.clone());
    let case = Case::with(fake).await?;
    let ask = json!({});
    let (first, second) = tokio::join!(case.deploy(&ask), async {
        gate.reached.acquire().await?.forget();
        let second = case.deploy(&ask).await;
        gate.go.add_permits(1);
        second
    });
    let (first, second) = (first?, second?);
    assert_eq!(first.status, StatusCode::OK, "{}", first.body);
    assert_eq!(second.status, StatusCode::CONFLICT, "{}", second.body);
    assert_eq!(second.class(), DEPLOY_RUNNING);
    assert_eq!(case.fake.asked(), 1);
    assert_eq!(case.states().await?, ["1 live"]);
    Ok(())
}

#[tokio::test]
async fn a_deploy_that_lost_its_lock_does_not_reach_the_engine() -> Fallible {
    let gate = Arc::new(Gate {
        reached: Semaphore::new(0),
        go: Semaphore::new(0),
    });
    let mut fake = Fake::new();
    fake.gate = Some(gate.clone());
    let case = Case::with(fake).await?;
    let ask = json!({});
    let (answer, ended) = tokio::join!(case.deploy(&ask), async {
        gate.reached.acquire().await?.forget();
        let mut admin = case.db.connect_admin().await?;
        let ended: i64 = sqlx::query_scalar(
            "SELECT count(pg_terminate_backend(pid)) FROM pg_locks \
             WHERE locktype = 'advisory' AND granted AND objsubid = 1 \
             AND database = (SELECT oid FROM pg_database WHERE datname = current_database())",
        )
        .fetch_one(&mut admin)
        .await?;
        gate.go.add_permits(1);
        Fallible::Ok(ended)
    });
    assert_eq!(ended?, 1);
    let answer = answer?;
    assert!(answer.status.is_server_error(), "{}", answer.body);
    assert_eq!(case.fake.asked(), 0);

    case.fake.sweep(&case.db).await?;
    assert_eq!(case.states().await?, ["1 failed"]);
    assert_eq!(case.step_errors().await?, [DEPLOY_NOT_SENT]);
    assert_eq!(case.fake.asked(), 0);
    Ok(())
}

#[tokio::test]
async fn the_sweeper_ends_a_deploy_that_stopped_after_any_step() -> Fallible {
    // The engine has the version from the end of step 2 on: a stop between the call and step 3 leaves step 2.
    for (step, state) in [(1, "failed"), (2, "live"), (3, "live"), (4, "live")] {
        let case = Case::stopped_after(step, "g2").await?;
        let asked = case.fake.asked();
        let swept = case.fake.sweep(&case.db).await?;
        assert!(swept.skipped.is_empty(), "step {step}: {:?}", swept.skipped);
        assert_eq!(case.state_of(2).await?, state, "step {step}");
        assert_eq!(case.fake.asked(), asked, "step {step}: deployed again");
        let live = case
            .states()
            .await?
            .iter()
            .filter(|line| line.ends_with(" live"))
            .count();
        assert_eq!(live, 1, "step {step}");

        // A second sweep finds nothing to do.
        let before = case.states().await?;
        case.fake.sweep(&case.db).await?;
        assert_eq!(case.states().await?, before, "step {step}");
    }

    // After step 5 the version is live, and a sweep leaves it so.
    let case = Case::new().await?;
    case.deployed().await?;
    case.fake.sweep(&case.db).await?;
    assert_eq!(case.states().await?, ["1 live"]);
    Ok(())
}

#[tokio::test]
async fn the_sweeper_waits_while_the_install_is_held() -> Fallible {
    let case = Case::stopped_after(2, "g2").await?;
    let before = case.states().await?;
    let held_at = Timestamp::now();
    case.db.hold(held_at).await?;
    let swept = case.fake.sweep(&case.db).await?;
    assert_eq!(swept.finished, 0);
    assert!(swept.skipped.is_empty(), "{:?}", swept.skipped);
    assert_eq!(case.states().await?, before);

    case.db.release(held_at).await?;
    assert_eq!(case.fake.sweep(&case.db).await?.finished, 1);
    assert_eq!(case.state_of(2).await?, "live");
    Ok(())
}

#[tokio::test]
async fn a_pipeline_that_cannot_be_settled_does_not_keep_the_others_from_it() -> Fallible {
    let case = Case::new().await?;
    case.deployed().await?;
    let made = send(
        &case.owner,
        "POST",
        &case.place.path(""),
        Some(&json!({ "name": "Returns" })),
    )
    .await?;
    assert_eq!(made.status, StatusCode::CREATED, "{}", made.body);
    let second = made.text("id")?;
    {
        let mut world = case.fake.world();
        world.engine_id = Uuid::now_v7();
        world.live = None;
        world.members = vec![member("returns", DatasetClass::Added)];
        world.reply = Reply::Lost;
    }
    let path = case.place.path(&format!("/{second}:deploy"));
    let answer = send(&case.owner, "POST", &path, Some(&json!({}))).await?;
    assert!(answer.status.is_server_error(), "{}", answer.body);

    // The sweeper goes by the id, so the one that cannot be settled comes first.
    let stopped = case.id.parse::<PipelineId>()?.as_uuid();
    assert!(stopped < second.parse::<PipelineId>()?.as_uuid());
    case.fake.world().unaskable.insert(stopped);
    let swept = case.fake.sweep(&case.db).await?;
    assert_eq!(
        swept,
        Swept {
            finished: 1,
            diverged: 0,
            skipped: vec![(stopped, "The engine does not answer.".to_owned())],
        }
    );
    assert_eq!(case.states().await?, ["1 live", "1 live"]);
    Ok(())
}

#[tokio::test]
async fn the_sweeper_leaves_a_deploy_that_runs_alone() -> Fallible {
    let case = Case::stopped_after(2, "g2").await?;
    let id = case.id.parse::<PipelineId>()?.as_uuid();
    let lock = case.db.store.session_lock("pipeline-deploy", id).await?;
    let lock = lock.ok_or("the lock is taken")?;
    assert_eq!(case.fake.sweep(&case.db).await?, Swept::default());
    assert_eq!(case.states().await?, ["1 live", "2 pending"]);

    // The database frees the lock when it sees the connection end, which can be a moment later.
    lock.release().await;
    let mut finished = 0;
    for _ in 0..50 {
        finished = case.fake.sweep(&case.db).await?.finished;
        if finished > 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(finished, 1);
    assert_eq!(case.state_of(2).await?, "live");
    Ok(())
}

#[tokio::test]
async fn without_an_engine_the_sweeper_settles_nothing() -> Fallible {
    let case = Case::stopped_after(2, "g2").await?;
    let swept = pipelines(&case.db, &Setup::default())
        .sweep(Duration::ZERO)
        .await
        .map_err(|e| format!("the sweep failed: {}", e.message()))?;
    assert_eq!(swept, Swept::default());
    assert_eq!(case.states().await?, ["1 live", "2 pending"]);
    Ok(())
}

#[tokio::test]
async fn a_deploy_the_engine_never_got_has_failed() -> Fallible {
    let case = Case::stopped_after(2, "g2").await?;
    let parent = Deployed {
        engine_pipeline_id: case.fake.world().engine_id,
        version: 1,
        fingerprint: "g1".to_owned(),
        deploy_id: None,
    };
    case.fake.world().live = Some(parent);
    case.fake.sweep(&case.db).await?;
    assert_eq!(case.states().await?, ["1 live", "2 failed"]);
    assert_eq!(case.step_errors().await?, [DEPLOY_NOT_SENT]);
    Ok(())
}

#[tokio::test]
async fn a_version_whose_deploy_is_unknown_is_ours_only_when_the_graph_proves_it() -> Fallible {
    // (the second graph, whether the engine still knows the deploy, the state after the sweep)
    for (graph, known, state) in [
        ("g2", true, "live"),
        ("g2", false, "live"),
        // A change of options, or none, leaves the graph as it was: only the deploy's id tells whose it is.
        ("g1", true, "live"),
        ("g1", false, "diverged"),
    ] {
        let case = Case::stopped_after(2, graph).await?;
        if !known {
            case.forget_deploy();
        }
        case.fake.sweep(&case.db).await?;
        assert_eq!(case.state_of(2).await?, state, "{graph}, known: {known}");
    }

    // A graph that depends on the clock differs each time: with the deploy's id it is still ours, without it not.
    for (known, state) in [(true, "live"), (false, "diverged")] {
        let case = Case::stopped_after(2, "g2").await?;
        if let Some(live) = &mut case.fake.world().live {
            live.fingerprint = "at another time".to_owned();
        }
        if !known {
            case.forget_deploy();
        }
        case.fake.sweep(&case.db).await?;
        assert_eq!(case.state_of(2).await?, state, "clock, known: {known}");
    }
    Ok(())
}

#[tokio::test]
async fn a_lost_answer_is_settled_by_the_sweeper() -> Fallible {
    let case = Case::new().await?;
    case.fake.world().reply = Reply::Lost;
    let answer = case.deploy(&json!({})).await?;
    assert!(answer.status.is_server_error(), "{}", answer.body);
    assert_eq!(case.states().await?, ["1 pending"]);
    let swept = case.fake.sweep(&case.db).await?;
    assert_eq!(swept.finished, 1);
    assert_eq!(case.states().await?, ["1 live"]);
    assert_eq!(case.fake.asked(), 1);
    Ok(())
}

#[tokio::test]
async fn a_refusal_of_the_engine_ends_the_deploy_and_the_next_one_is_a_new_version() -> Fallible {
    let case = Case::new().await?;
    case.fake.world().reply = Reply::Refuses;
    let answer = case.deploy(&json!({})).await?;
    assert_eq!(answer.class(), "ENGINE_REFUSED", "{}", answer.body);
    assert_eq!(case.states().await?, ["1 failed"]);
    case.fake.world().reply = Reply::Done;
    case.deployed().await?;
    assert_eq!(case.states().await?, ["1 failed", "2 live"]);
    Ok(())
}

#[tokio::test]
async fn an_engine_with_another_version_needs_a_deploy_that_accepts_it() -> Fallible {
    let case = Case::new().await?;
    case.fake.world().reply = Reply::OtherGraph;
    let answer = case.deploy(&json!({})).await?;
    assert_eq!(answer.class(), VERSION_DIVERGED, "{}", answer.body);
    assert_eq!(case.states().await?, ["1 diverged"]);

    case.fake.world().reply = Reply::Done;
    assert_eq!(case.deploy(&json!({})).await?.class(), VERSION_DIVERGED);
    assert_eq!(case.resume().await?.class(), VERSION_DIVERGED);
    assert_eq!(case.fake.asked(), 1);
    let answer = case.deploy(&json!({ "accept_diverged": true })).await?;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
    assert_eq!(case.state_of(2).await?, "live");

    // Someone deploys past the platform: the live version is not the engine's any more.
    if let Some(live) = &mut case.fake.world().live {
        live.version += 1;
        live.deploy_id = None;
    }
    let swept = case.fake.sweep(&case.db).await?;
    assert_eq!(swept.diverged, 1);
    assert_eq!(case.state_of(2).await?, "diverged");
    Ok(())
}

#[tokio::test]
async fn an_old_plan_is_not_deployed() -> Fallible {
    let case = Case::new().await?;
    let answer = case.deploy(&json!({ "fingerprint": "g0" })).await?;
    assert_eq!(answer.status, StatusCode::CONFLICT);
    assert_eq!(answer.class(), PLAN_STALE, "{}", answer.body);
    assert_eq!(case.fake.asked(), 0);
    Ok(())
}

#[tokio::test]
async fn decisions_name_the_plan_they_were_made_on() -> Fallible {
    let case = Case::new().await?;
    case.fake.world().members = vec![member("orders", DatasetClass::DefinitionChanged)];
    let answer = case
        .deploy(&json!({ "decisions": { "orders": "full_refresh" } }))
        .await?;
    assert_eq!(answer.status, StatusCode::BAD_REQUEST, "{}", answer.body);
    assert_eq!(case.fake.asked(), 0);
    assert_eq!(case.states().await?, ["1 saved"]);
    Ok(())
}

#[tokio::test]
async fn a_missing_decision_stops_only_its_own_deploy() -> Fallible {
    let case = Case::new().await?;
    case.fake.world().members = vec![member("orders", DatasetClass::DefinitionChanged)];
    let answer = case.deploy(&json!({})).await?;
    assert_eq!(answer.status, StatusCode::CONFLICT, "{}", answer.body);
    assert_eq!(answer.class(), DECISION_REQUIRED);
    assert_eq!(
        answer.body["error"]["details"]["datasets"][0]["name"],
        "orders"
    );
    assert_eq!(
        answer.body["error"]["details"]["datasets"][0]["decisions"],
        json!(["keep", "full_refresh"])
    );
    assert_eq!(
        answer.body["error"]["details"]["datasets"][0]["full_refresh_may_lose_data"],
        json!(true)
    );
    assert_eq!(case.states().await?, ["1 needs_decision"]);
    assert_eq!(case.resume().await?.class(), NO_OPEN_DEPLOY);

    let answer = case
        .deploy(&json!({ "decisions": { "orders": "keep" }, "fingerprint": "g1" }))
        .await?;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
    assert_eq!(case.state_of(2).await?, "live");
    let decisions = case.fake.world().asks[0].decisions.clone();
    assert_eq!(
        decisions,
        BTreeMap::from([("orders".to_owned(), Decision::Keep)])
    );
    Ok(())
}

#[tokio::test]
async fn files_that_make_no_graph_are_refused_with_the_place_of_each_problem() -> Fallible {
    let case = Case::new().await?;
    case.fake.world().problems = vec![
        GraphProblem {
            message: "The column `total` does not exist.".to_owned(),
            class: Some("UNRESOLVED_COLUMN.WITH_SUGGESTION".to_owned()),
            file: Some("orders.sql".to_owned()),
            line: Some(3),
            column: Some(8),
            dataset: Some("orders".to_owned()),
        },
        GraphProblem {
            message: "The graph has a cycle.".to_owned(),
            class: None,
            file: None,
            line: None,
            column: None,
            dataset: None,
        },
    ];
    let check = send(&case.owner, "POST", &case.at(":validate"), None).await?;
    assert_eq!(check.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(check.class(), GRAPH_INVALID, "{}", check.body);
    assert_eq!(
        check.body["error"]["details"]["problems"],
        json!([
            {
                "message": "The column `total` does not exist.",
                "class": "UNRESOLVED_COLUMN.WITH_SUGGESTION",
                "file": "orders.sql",
                "line": 3,
                "column": 8,
                "dataset": "orders",
            },
            { "message": "The graph has a cycle." },
        ])
    );
    assert_eq!(case.deploy(&json!({})).await?.class(), GRAPH_INVALID);
    assert_eq!(case.fake.asked(), 0);
    Ok(())
}

#[tokio::test]
async fn a_materialized_view_is_never_kept() -> Fallible {
    let case = Case::new().await?;
    let mut view = member("orders", DatasetClass::DefinitionChanged);
    view.kind = DatasetKind::MaterializedView;
    case.fake.world().members = vec![view];
    let plan = send(&case.owner, "POST", &case.at(":validate"), None).await?;
    let dataset = &plan.body["datasets"][0];
    assert_eq!(dataset["decisions"], json!(["full_refresh"]));
    assert_eq!(dataset["full_refresh_may_lose_data"], json!(false));
    let kept = case
        .deploy(&json!({ "decisions": { "orders": "keep" }, "fingerprint": "g1" }))
        .await?;
    assert!(kept.status.is_client_error(), "{}", kept.body);
    assert_eq!(case.fake.asked(), 0);
    let refreshed = case
        .deploy(&json!({ "decisions": { "orders": "full_refresh" }, "fingerprint": "g1" }))
        .await?;
    assert_eq!(refreshed.status, StatusCode::OK, "{}", refreshed.body);
    Ok(())
}

#[tokio::test]
async fn after_a_failed_fourth_step_both_ways_on_work() -> Fallible {
    // (whether the sources or a table refuse, the class, whether the open deploy is resumed)
    for (source, class, resumed) in [
        (false, TARGET_EXISTS, true),
        (false, TARGET_EXISTS, false),
        (true, FILTERED, true),
        (true, FILTERED, false),
    ] {
        let case = Case::new().await?;
        if source {
            case.fake.world().filtered_later = true;
        } else {
            case.fake.world().not_made = Some("orders".to_owned());
        }
        let answer = case.deploy(&json!({})).await?;
        assert_eq!(answer.class(), class, "{}", answer.body);
        assert_eq!(case.states().await?, ["1 pending"]);
        assert_eq!(case.step_errors().await?, [class]);

        // It waits for a person: the sweeper leaves it, and resuming while the cause stands is refused again.
        case.fake.sweep(&case.db).await?;
        assert_eq!(case.states().await?, ["1 pending"]);
        assert_eq!(case.resume().await?.class(), class);

        case.fake.world().filtered_later = false;
        case.fake.world().not_made = None;
        if resumed {
            let answer = case.resume().await?;
            assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
            assert_eq!(case.states().await?, ["1 live"]);
            assert_eq!(case.fake.asked(), 1, "resuming does not deploy again");
        } else {
            case.deployed().await?;
            assert_eq!(case.states().await?, ["1 superseded", "2 live"]);
            assert_eq!(case.fake.world().asks[1].parent, Some(1));
        }
    }
    Ok(())
}

#[tokio::test]
async fn a_deploy_that_never_reaches_the_engine_leaves_the_open_one_to_be_finished() -> Fallible {
    for (body, reply, changed, class, ended) in [
        (
            json!({ "fingerprint": "g0" }),
            Reply::Done,
            false,
            PLAN_STALE,
            "failed",
        ),
        (json!({}), Reply::Refuses, false, "ENGINE_REFUSED", "failed"),
        (
            json!({}),
            Reply::Done,
            true,
            DECISION_REQUIRED,
            "needs_decision",
        ),
    ] {
        let case = Case::new().await?;
        case.fake.world().not_made = Some("orders".to_owned());
        assert_eq!(case.deploy(&json!({})).await?.class(), TARGET_EXISTS);
        {
            let mut world = case.fake.world();
            world.not_made = None;
            world.reply = reply;
            if changed {
                world.members = vec![member("orders", DatasetClass::DefinitionChanged)];
            }
        }
        let answer = case.deploy(&body).await?;
        assert_eq!(answer.class(), class, "{}", answer.body);
        let second = format!("2 {ended}");
        assert_eq!(case.states().await?, ["1 pending", second.as_str()]);

        // It still waits for a person.
        case.fake.sweep(&case.db).await?;
        assert_eq!(case.states().await?, ["1 pending", second.as_str()]);
        let answer = case.resume().await?;
        assert_eq!(answer.status, StatusCode::OK, "{class}: {}", answer.body);
        assert_eq!(case.states().await?, ["1 live", second.as_str()]);
    }
    Ok(())
}

#[tokio::test]
async fn a_deploy_that_stopped_before_the_engine_had_it_leaves_the_open_one() -> Fallible {
    let case = Case::new().await?;
    case.fake.world().not_made = Some("orders".to_owned());
    assert_eq!(case.deploy(&json!({})).await?.class(), TARGET_EXISTS);
    case.fake.world().not_made = None;
    case.fake.world().reply = Reply::Refuses;
    assert_eq!(case.deploy(&json!({})).await?.class(), "ENGINE_REFUSED");

    // The rows as they were when the process of the second deploy ended after step 1.
    let mut tx = case
        .db
        .store
        .workspace(case.place.org, case.place.ws)
        .await?;
    for sql in [
        "UPDATE pipeline_versions SET state = 'superseded', deploy_ended_at = now() WHERE number = 1",
        "UPDATE pipeline_versions SET state = 'pending', deploy_step = 1, deploy_ended_at = NULL, \
         step_error = NULL WHERE number = 2",
    ] {
        sqlx::query(sql).execute(&mut *tx).await?;
    }
    tx.commit().await?;

    let answer = case.resume().await?;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
    assert_eq!(case.states().await?, ["1 live", "2 failed"]);
    Ok(())
}

#[tokio::test]
async fn a_pipeline_is_not_deleted_while_it_is_deployed() -> Fallible {
    let gate = Arc::new(Gate {
        reached: Semaphore::new(0),
        go: Semaphore::new(0),
    });
    let mut fake = Fake::new();
    fake.gate = Some(gate.clone());
    let case = Case::with(fake).await?;
    let ask = json!({});
    let (deployed, deleted) = tokio::join!(case.deploy(&ask), async {
        gate.reached.acquire().await?.forget();
        let deleted = send(&case.owner, "DELETE", &case.at(""), None).await;
        gate.go.add_permits(1);
        deleted
    });
    let (deployed, deleted) = (deployed?, deleted?);
    assert_eq!(deleted.status, StatusCode::CONFLICT, "{}", deleted.body);
    assert_eq!(deleted.class(), DEPLOY_RUNNING);
    assert_eq!(deployed.status, StatusCode::OK, "{}", deployed.body);
    assert_eq!(case.states().await?, ["1 live"]);

    // Afterwards it is, and the lock is free again.
    let deleted = send(&case.owner, "DELETE", &case.at(""), None).await?;
    assert!(deleted.status.is_success(), "{}", deleted.body);
    let restored = send(&case.owner, "POST", &case.at(":undelete"), None).await?;
    assert_eq!(restored.status, StatusCode::OK, "{}", restored.body);
    Ok(())
}

#[tokio::test]
async fn sources_and_names_are_checked_before_the_engine_is_asked() -> Fallible {
    for class in [NO_SOURCE, FILTERED] {
        let case = Case::new().await?;
        case.fake.world().unreadable = Some(class);
        let check = send(&case.owner, "POST", &case.at(":validate"), None).await?;
        assert_eq!(check.class(), class, "{}", check.body);
        assert_eq!(case.deploy(&json!({})).await?.class(), class);
        assert_eq!(case.fake.asked(), 0);
        assert_eq!(case.states().await?, ["1 failed"]);
    }
    let case = Case::new().await?;
    case.fake.world().taken = vec!["orders".to_owned()];
    let answer = case.deploy(&json!({})).await?;
    assert_eq!(answer.class(), TARGET_EXISTS, "{}", answer.body);
    assert_eq!(case.fake.asked(), 0);
    Ok(())
}

#[tokio::test]
async fn what_this_release_cannot_run_is_refused() -> Fallible {
    let case = Case::new().await?;
    let mut checked = member("orders", DatasetClass::Added);
    checked.check_actions = vec!["warn".to_owned(), "fail".to_owned()];
    case.fake.world().members = vec![checked];
    assert_eq!(
        case.deploy(&json!({})).await?.class(),
        CHECK_ACTION_UNSUPPORTED
    );
    let mut flow = member("orders", DatasetClass::Added);
    flow.auto_cdc = true;
    case.fake.world().members = vec![flow];
    assert_eq!(case.deploy(&json!({})).await?.class(), FLOW_UNSUPPORTED);
    assert_eq!(case.fake.asked(), 0);
    Ok(())
}

#[tokio::test]
async fn only_its_owner_deploys_python() -> Fallible {
    let case = Case::new().await?;
    let mut python = member("orders", DatasetClass::Added);
    python.user_code = true;
    case.fake.world().members = vec![python];
    let manager = case.fake.app(&case.db, case.place.person(), ALL)?;
    let check = send(&manager, "POST", &case.at(":validate"), None).await?;
    assert_eq!(check.status, StatusCode::OK, "{}", check.body);
    let answer = send(&manager, "POST", &case.at(":deploy"), Some(&json!({}))).await?;
    assert_eq!(answer.status, StatusCode::FORBIDDEN, "{}", answer.body);
    assert_eq!(answer.class(), USER_CODE_REQUIRES_OWNER);
    assert_eq!(case.fake.asked(), 0);

    // Nor does a manager finish what the owner began.
    case.fake.world().not_made = Some("orders".to_owned());
    assert_eq!(case.deploy(&json!({})).await?.class(), TARGET_EXISTS);
    case.fake.world().not_made = None;
    let answer = send(&manager, "POST", &case.at(":resume-deploy"), None).await?;
    assert_eq!(answer.class(), USER_CODE_REQUIRES_OWNER, "{}", answer.body);
    assert_eq!(case.resume().await?.status, StatusCode::OK);
    Ok(())
}

#[tokio::test]
async fn deploying_needs_manage() -> Fallible {
    let case = Case::new().await?;
    let writer = case
        .fake
        .app(&case.db, case.place.person(), &["read", "write"])?;
    let answer = send(&writer, "POST", &case.at(":deploy"), Some(&json!({}))).await?;
    assert_eq!(answer.status, StatusCode::FORBIDDEN, "{}", answer.body);
    let reader = case.fake.app(&case.db, case.place.person(), &["read"])?;
    let answer = send(&reader, "POST", &case.at(":validate"), None).await?;
    assert_eq!(answer.status, StatusCode::FORBIDDEN, "{}", answer.body);
    let stranger = case.fake.app(&case.db, case.place.person(), &[])?;
    for (method, rest, body) in [
        ("POST", ":deploy", Some(json!({}))),
        ("POST", ":validate", None),
        ("POST", ":resume-deploy", None),
        ("GET", "/plan", None),
    ] {
        let answer = send(&stranger, method, &case.at(rest), body.as_ref()).await?;
        assert_eq!(answer.status, StatusCode::NOT_FOUND, "{rest}");
        assert_eq!(answer.class(), NOT_FOUND, "{rest}");
    }
    // Every verb in another organization is none here.
    let elsewhere = Workspace::make(&case.db, "elsewhere").await?;
    let foreign = case.fake.app(&case.db, elsewhere.person(), ALL)?;
    let plan = get(&foreign, &case.at("/plan")).await?;
    assert_eq!(plan.status, StatusCode::NOT_FOUND, "{}", plan.body);
    let answer = send(&foreign, "POST", &case.at(":deploy"), Some(&json!({}))).await?;
    assert_eq!(answer.status, StatusCode::NOT_FOUND, "{}", answer.body);
    assert_eq!(case.fake.asked(), 0);
    assert_eq!(case.states().await?, ["1 saved"]);
    Ok(())
}

#[tokio::test]
async fn a_reader_sees_only_the_changed_datasets_whose_tables_they_may_see() -> Fallible {
    let case = Case::new().await?;
    let unchecked = get(&case.owner, &case.at("/plan")).await?;
    assert_eq!(unchecked.body["checked"], false, "{}", unchecked.body);

    case.fake.world().members = vec![
        member("orders", DatasetClass::Added),
        member("salaries", DatasetClass::Added),
        member("steady", DatasetClass::Unchanged),
    ];
    case.fake.world().hidden = vec!["salaries".to_owned()];
    let check = send(&case.owner, "POST", &case.at(":validate"), None).await?;
    assert_eq!(check.status, StatusCode::OK, "{}", check.body);

    let own = get(&case.owner, &case.at("/plan")).await?;
    assert_eq!(
        own.body["datasets"],
        json!([{ "name": "orders" }, { "name": "salaries" }])
    );
    let reader = case.fake.app(&case.db, case.place.person(), &["read"])?;
    let seen = get(&reader, &case.at("/plan")).await?;
    assert_eq!(seen.status, StatusCode::OK, "{}", seen.body);
    assert_eq!(seen.body["datasets"], json!([{ "name": "orders" }]));
    assert!(!seen.body.to_string().contains("salaries"), "{}", seen.body);
    Ok(())
}

/// A gate, and an engine whose dry runs wait at it.
fn gated() -> (Arc<Gate>, Fake) {
    let gate = Arc::new(Gate {
        reached: Semaphore::new(0),
        go: Semaphore::new(0),
    });
    let mut fake = Fake::new();
    fake.gate = Some(gate.clone());
    (gate, fake)
}

#[tokio::test]
async fn the_sources_follow_the_graph_and_those_that_ran_are_kept() -> Fallible {
    const SOURCES: &str = "SELECT concat_ws(' ', source_name, version, policy_version, \
         CASE WHEN retired_at IS NULL THEN 'used' ELSE 'retired' END) \
         FROM dataset_sources ORDER BY source_name";
    let case = Case::new().await?;
    let reading = |names: &[&str]| {
        let mut orders = member("orders", DatasetClass::Added);
        orders.reads = names.iter().map(|&name| name.to_owned()).collect();
        vec![orders]
    };
    case.fake.world().members = reading(&["a_ran", "b_stays", "c_unused"]);
    case.deployed().await?;
    assert_eq!(
        case.place.texts(&case.db, SOURCES).await?,
        ["a_ran 1 3 used", "b_stays 1 3 used", "c_unused 1 3 used"]
    );

    case.change("UPDATE dataset_sources SET first_run_at = now() WHERE source_name = 'a_ran'")
        .await?;
    {
        let mut world = case.fake.world();
        world.members = reading(&["b_stays", "d_new"]);
        world.policy = 4;
        world.fingerprint = "g2".to_owned();
    }
    case.deployed().await?;
    assert_eq!(
        case.place.texts(&case.db, SOURCES).await?,
        ["a_ran 1 3 retired", "b_stays 2 4 used", "d_new 2 4 used"]
    );
    let datasets = case
        .place
        .texts(
            &case.db,
            "SELECT DISTINCT dataset_id::text FROM dataset_sources",
        )
        .await?;
    assert_eq!(datasets.len(), 1, "a dataset keeps its id: {datasets:?}");
    let without_table = case
        .place
        .texts(
            &case.db,
            "SELECT source_name FROM dataset_sources WHERE target_table_id IS NULL",
        )
        .await?;
    assert!(without_table.is_empty(), "{without_table:?}");
    Ok(())
}

#[tokio::test]
async fn a_temporary_view_gets_no_table() -> Fallible {
    let case = Case::new().await?;
    let mut view = member("cleaned", DatasetClass::Added);
    view.kind = DatasetKind::TemporaryView;
    case.fake.world().members = vec![view, member("orders", DatasetClass::Added)];
    case.deployed().await?;
    assert_eq!(
        case.fake.world().made,
        BTreeSet::from(["orders".to_owned()])
    );
    let tables = case
        .place
        .texts(
            &case.db,
            "SELECT concat_ws(' ', dataset_name, target_table_id IS NOT NULL) \
             FROM dataset_sources ORDER BY dataset_name",
        )
        .await?;
    assert_eq!(tables, ["cleaned f", "orders t"]);
    Ok(())
}

#[tokio::test]
async fn a_reason_has_a_length_limit() -> Fallible {
    let case = Case::new().await?;
    // Characters are counted, not bytes.
    let answer = case
        .deploy(&json!({ "reason": "\u{e9}".repeat(1025) }))
        .await?;
    assert_eq!(answer.status, StatusCode::BAD_REQUEST, "{}", answer.body);
    assert_eq!(case.states().await?, ["1 saved"]);
    assert_eq!(case.fake.asked(), 0);
    let answer = case
        .deploy(&json!({ "reason": "\u{e9}".repeat(1024) }))
        .await?;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
    Ok(())
}

#[tokio::test]
async fn an_engine_that_moves_during_a_deploy_makes_its_plan_stale() -> Fallible {
    // Before the dry run: the plan is not made against the version the deploy began with.
    let (gate, fake) = gated();
    let case = Case::with(fake).await?;
    let ask = json!({});
    let (answer, moved) = tokio::join!(case.deploy(&ask), async {
        gate.reached.acquire().await?.forget();
        let foreign = case.fake.foreign(5);
        case.fake.world().live = Some(foreign);
        gate.go.add_permits(1);
        Fallible::Ok(())
    });
    moved?;
    let answer = answer?;
    assert_eq!(answer.status, StatusCode::CONFLICT, "{}", answer.body);
    assert_eq!(answer.class(), PLAN_STALE);
    assert_eq!(case.states().await?, ["1 failed"]);
    assert_eq!(case.fake.asked(), 0);

    // Between the dry run and the deploy.
    let case = Case::new().await?;
    let foreign = case.fake.foreign(5);
    case.fake.world().moves_to = Some(foreign);
    let answer = case.deploy(&ask).await?;
    assert_eq!(answer.status, StatusCode::CONFLICT, "{}", answer.body);
    assert_eq!(answer.class(), PLAN_STALE);
    assert_eq!(case.states().await?, ["1 failed"]);
    assert_eq!(case.fake.asked(), 0);
    Ok(())
}

#[tokio::test]
async fn a_deploy_starts_no_pipeline_that_a_person_stopped() -> Fallible {
    let case = Case::new().await?;
    assert_eq!(case.engine_state().await?, ["none"]);
    case.deployed().await?;
    assert_eq!(case.engine_state().await?, ["active"]);
    case.change("UPDATE pipelines SET engine_state = 'paused'")
        .await?;
    case.deployed().await?;
    assert_eq!(case.engine_state().await?, ["paused"]);
    case.change("UPDATE pipelines SET engine_state = 'stopped'")
        .await?;
    case.deployed().await?;
    assert_eq!(case.engine_state().await?, ["stopped"]);
    Ok(())
}

#[tokio::test]
async fn the_audit_record_says_what_was_deployed_and_why_not() -> Fallible {
    const RECORDS: &str = "SELECT jsonb_build_object('outcome', outcome, 'class', reason_class, \
         'by', principal_id::text, 'details', details)::text FROM audit_records \
         WHERE action = 'pipeline.deploy' ORDER BY insert_order";
    let case = Case::new().await?;
    let mut orders = member("orders", DatasetClass::DefinitionChanged);
    orders.operators_match = true;
    case.fake.world().members = vec![orders];
    let refused = case.deploy(&json!({ "reason": "too early" })).await?;
    assert_eq!(refused.class(), DECISION_REQUIRED, "{}", refused.body);
    let plan = send(&case.owner, "POST", &case.at(":validate"), None).await?;
    let manager = case.place.person();
    let app = case.fake.app(&case.db, manager, ALL)?;
    let answer = send(
        &app,
        "POST",
        &case.at(":deploy"),
        Some(&json!({
            "fingerprint": plan.text("fingerprint")?,
            "decisions": { "orders": "keep" },
            "reason": "new column",
        })),
    )
    .await?;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);

    let owner = case
        .place
        .texts(&case.db, "SELECT owner_principal::text FROM pipelines")
        .await?;
    let records = case
        .place
        .texts(&case.db, RECORDS)
        .await?
        .iter()
        .map(|line| serde_json::from_str(line))
        .collect::<Result<Vec<Value>, _>>()?;
    assert_eq!(records.len(), 2, "{records:?}");
    assert_eq!(records[0]["outcome"], "failed", "{}", records[0]);
    assert_eq!(records[0]["class"], DECISION_REQUIRED, "{}", records[0]);
    let made = &records[1];
    assert_eq!(made["outcome"], "allowed", "{made}");
    assert_eq!(
        made["by"],
        PersonId::from_uuid(manager.principal_id).to_string(),
        "{made}"
    );
    let details = &made["details"];
    assert_eq!(details["version"], answer.body["number"].to_string());
    assert_eq!(details["owner"], json!(owner[0]));
    assert_eq!(details["decisions"], r#"{"orders":"keep"}"#);
    assert_eq!(details["engine_version"], "1");
    assert_eq!(details["reason"], "new column");
    Ok(())
}

#[tokio::test]
async fn the_sweeper_waits_before_it_finishes_a_deploy() -> Fallible {
    let case = Case::new().await?;
    case.stopped_first_deploy().await?;
    let swept = case
        .fake
        .sweep_after(&case.db, Duration::from_secs(3600))
        .await?;
    assert_eq!(swept, Swept::default());
    assert_eq!(case.states().await?, ["1 pending"]);

    // An installation without an engine has nothing to ask.
    let without = pipelines(&case.db, &Setup::default())
        .sweep(Duration::ZERO)
        .await
        .map_err(|e| e.message().to_owned())?;
    assert_eq!(without, Swept::default());
    assert_eq!(case.states().await?, ["1 pending"]);

    let swept = case.fake.sweep(&case.db).await?;
    assert_eq!(swept.finished, 1, "{swept:?}");
    assert_eq!(case.states().await?, ["1 live"]);
    Ok(())
}

#[tokio::test]
async fn a_swept_deploy_is_recorded_as_its_deployers() -> Fallible {
    let case = Case::new().await?;
    let manager = case.place.person();
    let app = case.fake.app(&case.db, manager, ALL)?;
    let answer = send(&app, "POST", &case.at(":deploy"), Some(&json!({}))).await?;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
    case.change(STOPPED_AFTER_BIND).await?;
    assert_eq!(case.fake.sweep(&case.db).await?.finished, 1);
    let by = case
        .place
        .texts(
            &case.db,
            "SELECT principal_id::text FROM audit_records \
             WHERE action = 'pipeline.deploy' AND outcome = 'allowed'",
        )
        .await?;
    let manager = PersonId::from_uuid(manager.principal_id).to_string();
    assert_eq!(by, [manager.clone(), manager]);
    Ok(())
}

#[tokio::test]
async fn a_pipeline_that_cannot_be_asked_keeps_no_other_from_the_sweep() -> Fallible {
    let case = Case::new().await?;
    case.deployed().await?;
    let second = send(
        &case.owner,
        "POST",
        &case.place.path(""),
        Some(&json!({ "name": "Second" })),
    )
    .await?;
    assert_eq!(second.status, StatusCode::CREATED, "{}", second.body);
    {
        let mut world = case.fake.world();
        world.engine_id = Uuid::now_v7();
        world.live = None;
    }
    let path = case.place.path(&format!("/{}:deploy", second.text("id")?));
    let answer = send(&case.owner, "POST", &path, Some(&json!({}))).await?;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);

    let first: Uuid = case
        .place
        .texts(
            &case.db,
            "SELECT id::text FROM pipelines WHERE name = 'Orders'",
        )
        .await?
        .first()
        .ok_or("no first pipeline")?
        .parse()?;
    let foreign = case.fake.foreign(9);
    {
        let mut world = case.fake.world();
        world.live = Some(foreign);
        world.unaskable.insert(first);
    }
    let swept = case.fake.sweep(&case.db).await?;
    assert_eq!(swept.diverged, 1, "{swept:?}");
    assert_eq!(
        swept.skipped,
        [(first, "The engine does not answer.".to_owned())]
    );
    let states = case
        .place
        .texts(
            &case.db,
            "SELECT concat_ws(' ', p.name, v.state) FROM pipeline_versions v \
             JOIN pipelines p ON p.id = v.pipeline_id ORDER BY p.name",
        )
        .await?;
    assert_eq!(states, ["Orders live", "Second diverged"]);
    Ok(())
}

#[tokio::test]
async fn a_sweep_leaves_a_running_deploy_alone() -> Fallible {
    let (gate, fake) = gated();
    let case = Case::with(fake).await?;
    let ask = json!({});
    let (answer, swept) = tokio::join!(case.deploy(&ask), async {
        gate.reached.acquire().await?.forget();
        let swept = case.fake.sweep(&case.db).await;
        let states = case.states().await;
        gate.go.add_permits(1);
        Fallible::Ok((swept?, states?))
    });
    let (swept, during) = swept?;
    assert_eq!(swept, Swept::default());
    assert_eq!(during, ["1 pending"]);
    let answer = answer?;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
    assert_eq!(case.states().await?, ["1 live"]);
    assert_eq!(case.fake.asked(), 1);
    Ok(())
}

#[tokio::test]
async fn a_pipeline_the_engine_lost_has_diverged() -> Fallible {
    let case = Case::new().await?;
    case.deployed().await?;
    case.fake.world().live = None;
    let swept = case.fake.sweep(&case.db).await?;
    assert_eq!(swept.diverged, 1, "{swept:?}");
    assert_eq!(case.states().await?, ["1 diverged"]);
    let why = case
        .place
        .texts(
            &case.db,
            "SELECT step_error->>'message' FROM pipeline_versions",
        )
        .await?;
    assert!(why[0].contains("the record was lost"), "{why:?}");
    Ok(())
}

#[tokio::test]
async fn a_plan_is_up_to_date_until_another_version_is_live() -> Fallible {
    const PLAN: &str = "SELECT plan::text FROM pipeline_versions";
    let case = Case::new().await?;
    let writer = case
        .fake
        .app(&case.db, case.place.person(), &["read", "write"])?;
    let check = send(&writer, "POST", &case.at(":validate"), None).await?;
    assert_eq!(check.status, StatusCode::OK, "{}", check.body);
    let plan = get(&case.owner, &case.at("/plan")).await?;
    assert_eq!(plan.body["checked"], true, "{}", plan.body);
    assert_eq!(plan.body["up_to_date"], true, "{}", plan.body);

    case.deployed().await?;
    let plan = get(&case.owner, &case.at("/plan")).await?;
    assert_eq!(plan.body["up_to_date"], false, "{}", plan.body);

    // The plan of a deployed version is the record of what was deployed: a later check does not change it.
    let deployed = case.place.texts(&case.db, PLAN).await?;
    case.fake.world().members = vec![member("other", DatasetClass::Added)];
    let check = send(&writer, "POST", &case.at(":validate"), None).await?;
    assert_eq!(check.body["datasets"][0]["name"], "other", "{}", check.body);
    assert_eq!(case.place.texts(&case.db, PLAN).await?, deployed);
    Ok(())
}

#[tokio::test]
async fn a_repeated_deploy_with_one_key_deploys_once() -> Fallible {
    let case = Case::new().await?;
    let app = app(
        &case.db,
        case.place.person(),
        Setup {
            keys: Some(Idempotency::new(
                case.db.store.clone(),
                Arc::new(SystemClock),
            )),
            ..case.fake.setup(ALL)
        },
    )?;
    let (path, body) = (case.at(":deploy"), json!({}));
    let key = [("idempotency-key", "one")];
    let first = send_with(&app, "POST", &path, Some(&body), &key).await?;
    assert_eq!(first.status, StatusCode::OK, "{}", first.body);
    let again = send_with(&app, "POST", &path, Some(&body), &key).await?;
    assert_eq!(again.status, StatusCode::OK, "{}", again.body);
    assert_eq!(again.body, first.body);
    assert_eq!(case.fake.asked(), 1);
    assert_eq!(case.states().await?, ["1 live"]);
    Ok(())
}

#[tokio::test]
async fn a_pipeline_of_a_project_is_deployed_by_the_project() -> Fallible {
    let case = Case::new().await?;
    case.change("UPDATE pipelines SET managed_by = 'project:sales'")
        .await?;
    for answer in [case.deploy(&json!({})).await?, case.resume().await?] {
        assert_eq!(answer.status, StatusCode::CONFLICT, "{}", answer.body);
        assert_eq!(answer.class(), MANAGED_BY_PROJECT);
    }
    assert_eq!(case.states().await?, ["1 saved"]);
    assert_eq!(case.fake.asked(), 0);
    Ok(())
}
