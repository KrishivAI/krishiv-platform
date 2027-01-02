// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
#![expect(clippy::expect_used, reason = "tests")]

use std::error::Error;
use std::sync::Mutex;

use krishiv_platform_computes::compute_api::{AdminMember, MemberAdmin};
use krishiv_platform_computes::statement_api::{
    CancelAnswer, Column, EngineFailure, NoAnswer, Page, PageLimits, PageRead, Progress,
    ResultTypes, StatementEngine, Submission, Submitted, Target,
};
use krishiv_platform_engine_client::AdminClient;
use krishiv_platform_engine_client::load::LoadPlan;
use krishiv_platform_pipelines::OWNER_MAY_NOT_USE_COMPUTE;
use krishiv_platform_pipelines::seams::{Answer, Generation, RunAsk, Runs as _, Subject};
use krishiv_platform_testkit::TestDb;
use krishiv_platform_types::clock::SystemClock;
use serde_json::json;
use sqlx::{AssertSqlSafe, Executor as _};
use uuid::Uuid;

use super::*;
use crate::pipeline_runs::EngineRuns;

type TestResult = Result<(), Box<dyn Error>>;

/// Answers every view with the same words; `None` is no compute.
struct Same(Option<String>);

impl Plans for Same {
    fn plan<'a>(&'a self, _: &'a ClaimedView) -> BoxFuture<'a, Result<String, NoPlan>> {
        Box::pin(async { self.0.clone().ok_or(NoPlan::NoCompute) })
    }
}

/// An engine with one answer to `submit` and one page. It keeps what it was sent.
struct Engine {
    answer: Submitted,
    page: Page,
    sent: Mutex<Vec<Submission>>,
}

impl StatementEngine for Engine {
    fn takes_writes<'a>(&'a self, _: &'a Target) -> BoxFuture<'a, Result<bool, NoAnswer>> {
        Box::pin(async { Ok(false) })
    }

    fn submit<'a>(&'a self, s: &'a Submission) -> BoxFuture<'a, Result<Submitted, NoAnswer>> {
        Box::pin(async {
            self.sent.lock().expect("no panic under it").push(s.clone());
            Ok(self.answer.clone())
        })
    }

    fn submit_load<'a>(
        &'a self,
        _: &'a Target,
        _: LoadPlan,
    ) -> BoxFuture<'a, Result<Submitted, NoAnswer>> {
        Box::pin(async { Err(NoAnswer("no load is sent here".into())) })
    }

    fn progress<'a>(
        &'a self,
        _: &'a Target,
        _: Duration,
    ) -> BoxFuture<'a, Result<Progress, NoAnswer>> {
        Box::pin(async { Err(NoAnswer("not asked for".into())) })
    }

    fn page<'a>(
        &'a self,
        _: &'a Target,
        _: Option<&'a str>,
        _: Option<&'a ResultTypes>,
        _: PageLimits,
    ) -> BoxFuture<'a, Result<PageRead, NoAnswer>> {
        Box::pin(async { Ok(PageRead::Page(self.page.clone())) })
    }

    fn release<'a>(&'a self, _: &'a Target) -> BoxFuture<'a, ()> {
        Box::pin(async {})
    }

    fn cancel<'a>(&'a self, _: &'a Target) -> BoxFuture<'a, Result<CancelAnswer, NoAnswer>> {
        Box::pin(async { Ok(CancelAnswer::Cancelled) })
    }
}

const PLAN_ROW: &str = "the plan";

/// An engine that answers with `rows` of one column.
fn engine(rows: &[Option<&str>]) -> Engine {
    Engine {
        answer: Submitted::Accepted {
            engine_handle: Some("h1".to_owned()),
        },
        page: Page {
            columns: vec![Column {
                name: "plan".to_owned(),
                type_name: "string".to_owned(),
                nullable: false,
            }],
            rows: rows.iter().map(|cell| vec![json!(cell)]).collect(),
            next_cursor: None,
            oversized_row: false,
            types: None,
            arrow: Vec::new(),
        },
        sent: Mutex::default(),
    }
}

/// `main.sales` with the table `orders` and the view `v1`, whose owner is a person of the organization.
struct World {
    db: TestDb,
    org: Uuid,
    ws: Uuid,
    owner: Uuid,
    view: Uuid,
}

impl World {
    async fn new() -> Result<Self, Box<dyn Error>> {
        let w = Self {
            db: TestDb::new().await?,
            org: Uuid::new_v4(),
            ws: Uuid::new_v4(),
            owner: Uuid::new_v4(),
            view: Uuid::new_v4(),
        };
        let mut tx = w.db.store.organization(w.org).await?;
        (&mut *tx)
            .execute(w.sql(
                "INSERT INTO organizations (id, name, name_key) VALUES ({org}, 'o', 'o'); \
                 INSERT INTO principals (org_id, id, kind, name, name_key, email, email_key) \
                 VALUES ({org}, {owner}, 'person', 'a', 'a', 'a@x', 'a@x'); \
                 INSERT INTO endpoint_labels (region, label) VALUES ('local', 'w'); \
                 INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region) \
                 VALUES ({org}, {ws}, 'w', 'w', 'w', 'local')",
            ))
            .await?;
        tx.commit().await?;
        w.write(
            "INSERT INTO workspace_members (org_id, workspace_id, principal_id, added_by) \
             VALUES ({org}, {ws}, {owner}, {owner}); \
             INSERT INTO catalogs (org_id, workspace_id, id, name, name_key, kind, owner_id, created_by) \
             VALUES ({org}, {ws}, {ws}, 'main', 'main', 'managed', {owner}, {owner}); \
             INSERT INTO schemas (org_id, workspace_id, id, catalog_id, name, name_key, owner_id, created_by) \
             VALUES ({org}, {ws}, {ws}, {ws}, 'sales', 'sales', {owner}, {owner}); \
             INSERT INTO objects (org_id, workspace_id, id, schema_id, kind, ns_class, name, name_key, owner_id, \
                                  created_by) \
             VALUES ({org}, {ws}, {org}, {ws}, 'table', 'relation', 'orders', 'orders', {owner}, {owner}), \
                    ({org}, {ws}, {view}, {ws}, 'view', 'relation', 'v1', 'v1', {owner}, {owner}); \
             INSERT INTO tables (org_id, workspace_id, object_id, format, location, managed, created_by) \
             VALUES ({org}, {ws}, {org}, 'iceberg', 's3://x/y', true, {owner}); \
             INSERT INTO views (org_id, workspace_id, object_id, dialects, created_by) \
             VALUES ({org}, {ws}, {view}, '{\"spark\": \"SELECT id FROM orders\"}', {owner})",
        )
        .await?;
        Ok(w)
    }

    fn sql(&self, template: &str) -> AssertSqlSafe<String> {
        AssertSqlSafe(
            [
                ("{org}", self.org),
                ("{ws}", self.ws),
                ("{owner}", self.owner),
                ("{view}", self.view),
            ]
            .iter()
            .fold(template.to_owned(), |sql, (name, id)| {
                sql.replace(name, &format!("'{id}'"))
            }),
        )
    }

    async fn write(&self, statements: &str) -> TestResult {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        (&mut *tx).execute(self.sql(statements)).await?;
        tx.commit().await?;
        Ok(())
    }

    /// A compute of `owner` with the state asked for; a member of it takes sessions when `serves`.
    async fn compute(&self, name: &str, owner: Uuid, serves: bool) -> Result<Uuid, Box<dyn Error>> {
        let id = Uuid::now_v7();
        self.write(&format!(
            "INSERT INTO computes (org_id, workspace_id, id, name, name_key, endpoint_label, kind, size, profile, \
                                   backend, spark_version, owner_principal, created_by, idle_timeout, desired_state) \
             VALUES ({{org}}, {{ws}}, '{id}', '{name}', '{name}', 'caaaaaaaaaaaaaaaaaaaaaaa{name}', 'shared', 'small', \
                     'sql', 'local', '4.1', '{owner}', '{owner}', 1800, 'running')"
        ))
        .await?;
        if serves {
            self.write(&format!(
                "INSERT INTO compute_members (org_id, workspace_id, id, compute_id, size, state, start_cause, \
                                              accepts_new, address) \
                 VALUES ({{org}}, {{ws}}, '{}', '{id}', 'small', 'running', 'start', true, '127.0.0.1:15003')",
                Uuid::now_v7()
            ))
            .await?;
        }
        Ok(id)
    }

    fn lineage(&self, plans: impl Plans + 'static) -> ViewLineage {
        ViewLineage {
            store: self.db.store.clone(),
            plans: Arc::new(plans),
        }
    }

    /// The plans of the computes, with `engine` behind each of them.
    fn plans(&self, engine: &Arc<Engine>) -> ComputePlans {
        let clock = Arc::new(SystemClock);
        ComputePlans {
            store: self.db.store.clone(),
            statements: Arc::new(StatementApi::new(
                self.db.store.clone(),
                Arc::new(DecisionStatements::new(
                    self.db.store.clone(),
                    clock.clone(),
                )),
                engine.clone(),
                clock.clone(),
            )),
            access: DecisionStatements::new(self.db.store.clone(), clock),
        }
    }

    async fn claimed(&self) -> Result<ClaimedView, Box<dyn Error>> {
        let due = DueView {
            org_id: self.org,
            workspace_id: self.ws,
            view_id: self.view,
        };
        view_lineage::claim(&self.db.store, due)
            .await?
            .ok_or_else(|| "nothing to claim".into())
    }

    /// What the plan of the view is with `engine` behind the computes, or the words for why there is none.
    async fn planned(&self, engine: &Arc<Engine>) -> Result<String, Box<dyn Error>> {
        let claimed = self.claimed().await?;
        let planned = self.plans(engine).plan(&claimed).await;
        self.write("UPDATE lineage_views SET next_attempt_at = now()")
            .await?;
        Ok(planned.unwrap_or_else(|e| e.to_string()))
    }

    /// `<incomplete> <attempts> <edges> <whether it is due again later>` of the view.
    async fn state(&self) -> Result<String, Box<dyn Error>> {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        Ok(sqlx::query_scalar(
            "SELECT concat_ws(' ', v.incomplete, v.attempts, \
                              (SELECT string_agg(e.source_object, ',') FROM lineage_view_edges e \
                               WHERE e.view_id = v.view_id), \
                              v.next_attempt_at > now()) \
             FROM lineage_views v WHERE v.view_id = $1",
        )
        .bind(self.view)
        .fetch_one(&mut *tx)
        .await?)
    }
}

/// The engine's plan of a query on `main.sales.orders`.
fn plan() -> String {
    json!({
        "schema_version": "krishiv.analyze.v1",
        "partial": false,
        "securables": [{"kind": "table", "name": ["main", "sales", "orders"]}],
        "lineage": [],
        "filters": [],
        "warnings": [],
    })
    .to_string()
}

#[tokio::test]
async fn a_pass_stores_what_a_due_view_reads_and_then_has_nothing_to_do() -> TestResult {
    let w = World::new().await?;
    w.compute("ab", w.owner, false).await?;
    let lineage = w.lineage(Same(Some(plan())));
    assert_eq!(lineage.pass().await?, 1);
    assert_eq!(w.state().await?, "f 1 orders");
    assert_eq!(lineage.pass().await?, 0);
    Ok(())
}

#[tokio::test]
async fn a_view_without_a_usable_plan_stays_incomplete_and_waits() -> TestResult {
    let w = World::new().await?;
    w.compute("ab", w.owner, false).await?;
    // No plan first: that attempt does not count.
    for (attempts, plans) in [None, Some("not JSON".to_owned()), Some("{}".to_owned())]
        .into_iter()
        .enumerate()
    {
        let lineage = w.lineage(Same(plans));
        assert_eq!(lineage.pass().await?, 1);
        assert_eq!(w.state().await?, format!("t {attempts} t"));
        assert_eq!(lineage.pass().await?, 0, "it waits");
        w.write("UPDATE lineage_views SET next_attempt_at = now()")
            .await?;
    }
    Ok(())
}

#[tokio::test]
async fn the_loop_registers_its_source_works_and_ends_when_told() -> TestResult {
    let w = World::new().await?;
    w.compute("ab", w.owner, false).await?;
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let running = tokio::spawn(w.lineage(Same(Some(plan()))).run(async {
        let _ = stopped.await;
    }));
    tokio::time::timeout(Duration::from_secs(30), async {
        while w.state().await? != "f 1 orders" {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        Ok::<_, Box<dyn Error>>(())
    })
    .await??;
    stop.send(()).map_err(|()| "the loop had ended")?;
    tokio::time::timeout(Duration::from_secs(30), running).await??;
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    let coverage = krishiv_platform_records::lineage::coverage(&mut tx, w.org, w.ws).await?;
    assert!(
        coverage
            .recorded
            .iter()
            .any(|c| c.source == krishiv_platform_records::lineage::LineageSource::View),
        "{coverage:?}"
    );
    Ok(())
}

#[tokio::test]
async fn the_plan_comes_from_the_first_serving_compute_the_owner_may_use() -> TestResult {
    let w = World::new().await?;
    let engine = Arc::new(engine(&[Some(PLAN_ROW)]));
    let nobody = NoPlan::NoCompute.to_string();
    assert_eq!(w.planned(&engine).await?, nobody);

    // One of somebody else, and one of the owner's that has no member yet.
    let other = Uuid::new_v4();
    let mut tx = w.db.store.organization(w.org).await?;
    (&mut *tx)
        .execute(AssertSqlSafe(format!(
            "INSERT INTO principals (org_id, id, kind, name, name_key, email, email_key) \
             VALUES ('{}', '{other}', 'person', 'b', 'b', 'b@x', 'b@x')",
            w.org
        )))
        .await?;
    tx.commit().await?;
    w.compute("ab", other, true).await?;
    w.compute("ac", w.owner, false).await?;
    assert_eq!(w.planned(&engine).await?, nobody);
    assert!(engine.sent.lock().expect("no panic under it").is_empty());

    w.compute("ad", w.owner, true).await?;
    assert_eq!(w.planned(&engine).await?, PLAN_ROW);
    let sent = engine.sent.lock().expect("no panic under it");
    let [sent] = sent.as_slice() else {
        return Err(format!("{} statements", sent.len()).into());
    };
    assert_eq!(sent.text, "EXPLAIN FORMAT JSON SELECT id FROM orders");
    Ok(())
}

#[tokio::test]
async fn a_text_that_is_not_one_query_never_reaches_the_engine() -> TestResult {
    let w = World::new().await?;
    w.compute("ab", w.owner, true).await?;
    w.write(
        "UPDATE views SET dialects = '{\"spark\": \"SELECT 1; DROP TABLE t\"}', version = version + 1",
    )
    .await?;
    let engine = Arc::new(engine(&[Some("{}")]));
    let refused = w.plans(&engine).plan(&w.claimed().await?).await;
    assert!(matches!(refused, Err(NoPlan::NotAQuery)));
    assert!(engine.sent.lock().map_err(|_| "poisoned")?.is_empty());
    Ok(())
}

#[tokio::test]
async fn an_answer_that_is_no_whole_plan_is_not_used() -> TestResult {
    let w = World::new().await?;
    w.compute("ab", w.owner, true).await?;
    let refused = Engine {
        answer: Submitted::Refused(EngineFailure {
            class: "TABLE_OR_VIEW_NOT_FOUND".to_owned(),
            sqlstate: None,
            start: None,
            stop: None,
            message: "SELECT secret".to_owned(),
        }),
        ..engine(&[])
    };
    let cut = NoPlan::Cut.to_string();
    let none = NoPlan::Refused("an answer without a plan".to_owned()).to_string();
    for (engine, want) in [
        (engine(&[Some("a"), Some("b")]), cut.as_str()),
        (engine(&[]), &none),
        (engine(&[None]), &none),
        // The message can quote the view, so the log has the class alone.
        (refused, "no plan of the engine: TABLE_OR_VIEW_NOT_FOUND"),
    ] {
        assert_eq!(w.planned(&Arc::new(engine)).await?, want);
    }
    Ok(())
}

#[test]
fn a_refusal_is_named_without_the_engines_words() {
    let failure = || EngineFailure {
        class: "C".to_owned(),
        sqlstate: None,
        start: None,
        stop: None,
        message: "secret".to_owned(),
    };
    for (refused, want) in [
        (McpRefused::Starting, "the compute does not serve"),
        (McpRefused::NotServing, "the compute does not serve"),
        (
            McpRefused::NotReadOnly,
            "the engine has no read-only session",
        ),
        (McpRefused::NotAllowed(failure()), "C"),
        (McpRefused::Engine(failure()), "C"),
        (
            McpRefused::NotShown("secret".to_owned()),
            "the plan cannot be shown as text",
        ),
    ] {
        assert_eq!(reason(refused), want);
    }
    let error = ApiError::not_found();
    assert_eq!(
        reason(McpRefused::Api(Box::new(ApiError::not_found()))),
        error.to_string()
    );
    assert_eq!(
        reason(McpRefused::NoAnswer("down".into())),
        "the member's engine did not answer: down"
    );
}

#[tokio::test]
async fn work_without_a_request_records_a_refused_run() -> TestResult {
    let w = World::new().await?;
    let other = Uuid::new_v4();
    let mut tx = w.db.store.organization(w.org).await?;
    (&mut *tx)
        .execute(AssertSqlSafe(format!(
            "INSERT INTO principals (org_id, id, kind, name, name_key, email, email_key) \
             VALUES ('{}', '{other}', 'person', 'b', 'b', 'b@x', 'b@x')",
            w.org
        )))
        .await?;
    tx.commit().await?;
    let compute = w.compute("ab", w.owner, true).await?;
    let access = DecisionStatements::new(w.db.store.clone(), Arc::new(SystemClock));
    let refused = || async {
        let mut tx = w.db.store.workspace(w.org, w.ws).await?;
        let found: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM audit_records \
             WHERE org_id = $1 AND workspace_id = $2 AND outcome = 'denied'",
        )
        .bind(w.org)
        .bind(w.ws)
        .fetch_one(&mut *tx)
        .await?;
        Ok::<_, Box<dyn Error>>(found)
    };
    let allowed = access
        .decide_for_pipeline(w.org, w.owner, w.ws, compute)
        .await
        .map_err(|e| e.message().to_owned())?;
    assert!(matches!(allowed, RunDecision::Allowed { .. }));
    assert_eq!(refused().await?, 0);
    let denied = access
        .decide_for_pipeline(w.org, other, w.ws, compute)
        .await
        .map_err(|e| e.message().to_owned())?;
    assert!(!matches!(denied, RunDecision::Allowed { .. }));
    assert_eq!(refused().await?, 1);
    Ok(())
}

#[tokio::test]
async fn work_without_a_request_goes_by_who_is_in_the_workspace() -> TestResult {
    let w = World::new().await?;
    let (team, service) = (Uuid::new_v4(), Uuid::new_v4());
    let mut tx = w.db.store.organization(w.org).await?;
    (&mut *tx)
        .execute(AssertSqlSafe(format!(
            "INSERT INTO principals (org_id, id, kind, name, name_key) \
             VALUES ('{org}', '{team}', 'team', 't', 't'), \
                    ('{org}', '{service}', 'service', 's', 's'); \
             INSERT INTO team_members (org_id, team_id, principal_id) \
             VALUES ('{org}', '{team}', '{owner}')",
            org = w.org,
            owner = w.owner,
        )))
        .await?;
    tx.commit().await?;
    let compute = w.compute("ab", w.owner, true).await?;
    let access = DecisionStatements::new(w.db.store.clone(), Arc::new(SystemClock));
    let allowed = async |who: Uuid| -> Result<bool, Box<dyn Error>> {
        let answer = access
            .decide_for_pipeline(w.org, who, w.ws, compute)
            .await
            .map_err(|e| e.message().to_owned())?;
        Ok(matches!(answer, RunDecision::Allowed { .. }))
    };
    let run_on = |who: Uuid| {
        format!(
            "INSERT INTO grants (org_id, workspace_id, id, object_type, object_id, verb, kind, grantee_id, \
                                 granted_by) \
             VALUES ({{org}}, {{ws}}, gen_random_uuid(), 'compute', '{compute}', 'RUN', '', '{who}', {{owner}})"
        )
    };
    assert!(allowed(w.owner).await?, "a member, and the compute's owner");

    w.write(
        "DELETE FROM workspace_members; \
         INSERT INTO org_role_bindings (org_id, principal_id, role, bound_by) \
         VALUES ({org}, {owner}, 'org_admin', {owner})",
    )
    .await?;
    assert!(!allowed(w.owner).await?, "not in the workspace any more");
    w.write(&run_on(w.owner)).await?;
    assert!(!allowed(w.owner).await?, "a grant is no membership");

    w.write(&format!(
        "INSERT INTO workspace_members (org_id, workspace_id, principal_id, added_by) \
         VALUES ({{org}}, {{ws}}, '{team}', {{owner}})"
    ))
    .await?;
    assert!(allowed(w.owner).await?, "a member by a team");

    assert!(!allowed(service).await?, "it holds nothing");
    w.write(&run_on(service)).await?;
    w.write(&format!(
        "INSERT INTO grants (org_id, workspace_id, id, object_type, object_id, verb, kind, grantee_id, granted_by) \
         VALUES ({{org}}, {{ws}}, gen_random_uuid(), 'workspace', {{ws}}, 'USE', '', '{service}', {{owner}})"
    ))
    .await?;
    assert!(allowed(service).await?, "it goes by its grants");
    Ok(())
}

/// Reaches no engine.
struct NoMembers;

impl MemberAdmin for NoMembers {
    fn client<'a>(&'a self, _: &'a AdminMember) -> BoxFuture<'a, Option<AdminClient>> {
        Box::pin(async { None })
    }

    fn trust_roots(&self) -> BoxFuture<'_, Option<String>> {
        Box::pin(async { None })
    }
}

#[tokio::test]
async fn a_pipeline_runs_only_on_a_compute_that_its_owner_may_use_now() -> TestResult {
    let w = World::new().await?;
    let compute = w.compute("ab", w.owner, true).await?;
    let runs = EngineRuns::new(
        w.db.store.clone(),
        Arc::new(NoMembers),
        Arc::new(SystemClock),
    );
    let ask = RunAsk {
        request_id: Uuid::new_v4(),
        token: 1,
        generation: Generation {
            compute_id: compute,
            number: 1,
        },
        version: 1,
        datasets: Vec::new(),
        full_refresh: Vec::new(),
    };
    let class = |owner| {
        let (runs, ask) = (&runs, &ask);
        let subject = Subject {
            org_id: w.org,
            workspace_id: w.ws,
            pipeline_id: Uuid::new_v4(),
            name: "orders".to_owned(),
            storage: "orders".to_owned(),
            owner,
        };
        async move {
            match runs.start(&subject, ask).await {
                Ok(Answer::Refused(e)) => e.class().map(ToOwned::to_owned),
                Ok(_) | Err(_) => None,
            }
        }
    };
    assert_eq!(
        class(Uuid::new_v4()).await.as_deref(),
        Some(OWNER_MAY_NOT_USE_COMPUTE)
    );
    // The owner of the compute gets past it, and there is no such pipeline.
    assert_ne!(
        class(w.owner).await.as_deref(),
        Some(OWNER_MAY_NOT_USE_COMPUTE)
    );
    Ok(())
}
