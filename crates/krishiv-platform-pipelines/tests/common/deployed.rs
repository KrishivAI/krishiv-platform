// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! An engine and a catalog that answer what a test tells them, and a pipeline whose deploys go to them.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use axum::Router;
use axum::http::StatusCode;
use krishiv_platform_api::Caller;
use krishiv_platform_pipelines::project::Files;
use krishiv_platform_pipelines::seams::{
    DatasetClass, DatasetColumn, DatasetKind, DeployAsk, Deployed, DryRun, Engine, EngineOn,
    GraphProblem, Member, SeamFuture, Source, Sources, Subject, TableRights, Tables, UsedName,
    graph_refused,
};
use krishiv_platform_pipelines::{DEPLOY_UNAVAILABLE, Swept, TARGET_EXISTS};
use krishiv_platform_store::TenantTx;
use krishiv_platform_testkit::TestDb;
use krishiv_platform_types::{ApiError, ErrorCode};
use serde_json::{Value, json};
use tokio::sync::Semaphore;
use uuid::Uuid;

use crate::common::{Answer, Fallible, Setup, Workspace, app, pipelines, send};

/// The class of a source with a row filter or a column mask.
pub(crate) const FILTERED: &str = "KRISHIV_PIPELINE_SOURCE_FILTERED";

pub(crate) const STOPPED_AFTER_BIND: &str = "UPDATE pipeline_versions SET state = 'pending', deploy_step = 3, \
     deploy_ended_at = NULL WHERE number = 1";

/// How the engine answers a deploy.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum Reply {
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
pub(crate) struct World {
    pub(crate) engine_id: Uuid,
    pub(crate) live: Option<Deployed>,
    pub(crate) fingerprint: String,
    pub(crate) members: Vec<Member>,
    pub(crate) reply: Reply,
    pub(crate) asks: Vec<DeployAsk>,
    /// The class a source is refused with when the graph is read, and when the deploy holds its sources.
    pub(crate) unreadable: Option<&'static str>,
    pub(crate) filtered_later: bool,
    /// The views that a run reads through.
    pub(crate) views: Vec<UsedName>,
    pub(crate) taken: Vec<String>,
    /// The name of a dataset whose table cannot be made.
    pub(crate) not_made: Option<String>,
    pub(crate) made: BTreeSet<String>,
    /// Whose rights each table was made with, in turn.
    pub(crate) made_as: Vec<Uuid>,
    /// The tables that exist, by name.
    pub(crate) tables: BTreeMap<String, Uuid>,
    /// Whether the caller may browse, read and manage the tables; `None` is all of it.
    pub(crate) rights: Option<(bool, bool, bool)>,
    pub(crate) hidden: Vec<String>,
    /// Why the files make no graph.
    pub(crate) problems: Vec<GraphProblem>,
    /// The policy version of every source.
    pub(crate) policy: i64,
    /// What another client deploys right after the next dry run.
    pub(crate) moves_to: Option<Deployed>,
    /// Pipelines whose engine does not answer.
    pub(crate) unaskable: BTreeSet<Uuid>,
    /// The connection that every source is read through.
    pub(crate) connection: Option<Uuid>,
    /// The class that a graph is refused with because the installation does not run it.
    pub(crate) not_run: Option<&'static str>,
    /// The newest engine of every compute.
    pub(crate) engine: Option<EngineOn>,
    /// Whose rights each check on a named engine was made with, and on which engine.
    pub(crate) checked: Vec<(Uuid, EngineOn)>,
}

/// Holds a dry run, or a table that was just made, until the test lets it go.
pub(crate) struct Gate {
    pub(crate) reached: Semaphore,
    pub(crate) go: Semaphore,
}

#[derive(Clone)]
pub(crate) struct Fake {
    pub(crate) world: Arc<Mutex<World>>,
    pub(crate) gate: Option<Arc<Gate>>,
    /// The same once a table is made.
    pub(crate) made_gate: Option<Arc<Gate>>,
}

impl Fake {
    /// An engine without the pipeline, and a graph of one new streaming table.
    pub(crate) fn new() -> Self {
        Self {
            world: Arc::new(Mutex::new(World {
                engine_id: Uuid::now_v7(),
                fingerprint: "g1".to_owned(),
                members: vec![member("orders", DatasetClass::Added)],
                policy: 3,
                ..World::default()
            })),
            gate: None,
            made_gate: None,
        }
    }

    pub(crate) fn world(&self) -> MutexGuard<'_, World> {
        self.world.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn asked(&self) -> usize {
        self.world().asks.len()
    }

    pub(crate) fn setup(&self, holds: &'static [&'static str]) -> Setup {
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

    pub(crate) fn app(
        &self,
        db: &TestDb,
        caller: Caller,
        holds: &'static [&'static str],
    ) -> Fallible<Router> {
        app(db, caller, self.setup(holds))
    }

    /// The engine's record of a `version` that was not deployed here.
    pub(crate) fn foreign(&self, version: u64) -> Deployed {
        Deployed {
            engine_pipeline_id: self.world().engine_id,
            version,
            fingerprint: "foreign".to_owned(),
            deploy_id: None,
        }
    }

    pub(crate) async fn sweep(&self, db: &TestDb) -> Fallible<Swept> {
        self.sweep_after(db, Duration::ZERO).await
    }

    pub(crate) async fn sweep_after(&self, db: &TestDb, idle: Duration) -> Fallible<Swept> {
        pipelines(db, &self.setup(&[]))
            .sweep(idle)
            .await
            .map_err(|e| format!("the sweep failed: {}", e.message()).into())
    }
}

pub(crate) fn member(name: &str, class: DatasetClass) -> Member {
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
        checks: Vec::new(),
        auto_cdc: false,
        auto_cdc_flow: None,
        connections: Vec::new(),
    }
}

pub(crate) fn refusal(class: &str) -> ApiError {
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

    fn engine_of<'a>(
        &'a self,
        _org: Uuid,
        _workspace: Uuid,
        _compute: Uuid,
    ) -> SeamFuture<'a, Option<EngineOn>> {
        Box::pin(async { Ok(self.world().engine.clone()) })
    }

    fn dry_run_on<'a>(
        &'a self,
        on: &'a EngineOn,
        subject: &'a Subject,
        _files: &'a Files,
    ) -> SeamFuture<'a, DryRun> {
        Box::pin(async {
            let mut world = self.world();
            world.checked.push((subject.owner, on.clone()));
            if world.unaskable.contains(&subject.pipeline_id) {
                return Err(ApiError::new(ErrorCode::Conflict, "No engine answers.")
                    .with_class(DEPLOY_UNAVAILABLE, None));
            }
            if !world.problems.is_empty() {
                return Err(graph_refused(&world.problems));
            }
            Ok(DryRun {
                graph: format!("graph-{}", world.fingerprint),
                fingerprint: world.fingerprint.clone(),
                compared_with: world.live.as_ref().map(|live| live.version),
                members: world.members.clone(),
            })
        })
    }

    fn may_run(&self, _run: &DryRun) -> Result<(), ApiError> {
        self.world()
            .not_run
            .map_or(Ok(()), |class| Err(refusal(class)))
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

impl Fake {
    pub(crate) fn sources_of(&self, run: &DryRun) -> Result<Vec<Source>, ApiError> {
        let (unreadable, policy, connection_id) = {
            let world = self.world();
            (world.unreadable, world.policy, world.connection)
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
                    connection_id,
                })
            })
            .collect())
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
        Box::pin(async { self.sources_of(run) })
    }

    fn resolve_for_run<'a>(
        &'a self,
        _tx: &'a mut TenantTx,
        _subject: &'a Subject,
        run: &'a DryRun,
    ) -> SeamFuture<'a, Vec<Source>> {
        Box::pin(async { self.sources_of(run) })
    }

    fn used_names<'a>(
        &'a self,
        _tx: &'a mut TenantTx,
        _subject: &'a Subject,
        _run: &'a DryRun,
    ) -> SeamFuture<'a, Vec<UsedName>> {
        Box::pin(async { Ok(self.world().views.clone()) })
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
    fn rights<'a>(
        &'a self,
        _tx: &'a mut TenantTx,
        _caller: &'a Caller,
        full_name: &'a str,
    ) -> SeamFuture<'a, Option<TableRights>> {
        Box::pin(async move {
            let world = self.world();
            let name = full_name.rsplit('.').next().unwrap_or(full_name);
            if world.hidden.iter().any(|hidden| hidden == name) {
                return Ok(None);
            }
            let (browse, select, manage) = world.rights.unwrap_or((true, true, true));
            Ok(world.tables.get(name).map(|table_id| TableRights {
                table_id: *table_id,
                browse,
                select,
                manage,
            }))
        })
    }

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
        subject: &'a Subject,
        engine_pipeline_id: Uuid,
        member: &'a Member,
    ) -> SeamFuture<'a, Uuid> {
        Box::pin(async move {
            let table = Uuid::now_v7();
            {
                let mut world = self.world();
                assert_eq!(engine_pipeline_id, world.engine_id);
                if world.not_made.as_ref() == Some(&member.name) {
                    return Err(refusal(TARGET_EXISTS));
                }
                world.made.insert(member.name.clone());
                world.made_as.push(subject.owner);
                world.tables.insert(member.name.clone(), table);
            }
            if let Some(gate) = &self.made_gate {
                gate.reached.add_permits(1);
                if let Ok(permit) = gate.go.acquire().await {
                    permit.forget();
                }
            }
            Ok(table)
        })
    }
}

/// A pipeline, its owner's routes and the engine behind them.
pub(crate) struct Case {
    pub(crate) db: TestDb,
    pub(crate) place: Workspace,
    pub(crate) fake: Fake,
    /// Who made the pipeline, and so owns it.
    pub(crate) maker: Caller,
    pub(crate) owner: Router,
    pub(crate) id: String,
}

impl Case {
    pub(crate) async fn new() -> Fallible<Self> {
        Self::with(Fake::new()).await
    }

    pub(crate) async fn with(fake: Fake) -> Fallible<Self> {
        let db = TestDb::new().await?;
        let place = Workspace::make(&db, "w").await?;
        let maker = place.person();
        let owner = fake.app(&db, maker, &[])?;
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
            maker,
            owner,
            id,
        })
    }

    pub(crate) fn at(&self, rest: &str) -> String {
        self.place.path(&format!("/{}{rest}", self.id))
    }

    pub(crate) async fn deploy(&self, body: &Value) -> Fallible<Answer> {
        send(&self.owner, "POST", &self.at(":deploy"), Some(body)).await
    }

    pub(crate) async fn resume(&self) -> Fallible<Answer> {
        send(&self.owner, "POST", &self.at(":resume-deploy"), None).await
    }

    pub(crate) async fn deployed(&self) -> Fallible {
        let answer = self.deploy(&json!({})).await?;
        assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
        assert_eq!(answer.text("state")?, "live");
        Ok(())
    }

    /// Each version's number and state, the oldest first.
    pub(crate) async fn states(&self) -> Fallible<Vec<String>> {
        self.place
            .texts(
                &self.db,
                "SELECT concat_ws(' ', number, state) FROM pipeline_versions ORDER BY number",
            )
            .await
    }

    pub(crate) async fn state_of(&self, number: usize) -> Fallible<String> {
        let states = self.states().await?;
        let line = states.get(number - 1).ok_or("no such version")?;
        Ok(line.split(' ').nth(1).unwrap_or_default().to_owned())
    }

    pub(crate) async fn step_errors(&self) -> Fallible<Vec<String>> {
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
    pub(crate) async fn stopped_after(step: i16, fingerprint: &str) -> Fallible<Self> {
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
    pub(crate) async fn change(&self, statement: &'static str) -> Fallible {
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
    pub(crate) async fn stopped_first_deploy(&self) -> Fallible {
        self.deployed().await?;
        self.change(STOPPED_AFTER_BIND).await
    }

    pub(crate) async fn engine_state(&self) -> Fallible<Vec<String>> {
        self.place
            .texts(
                &self.db,
                "SELECT coalesce(engine_state, 'none') FROM pipelines",
            )
            .await
    }

    /// The engine forgets which deploy its version came from, as after a restart.
    pub(crate) fn forget_deploy(&self) {
        if let Some(live) = &mut self.fake.world().live {
            live.deploy_id = None;
        }
    }
}
