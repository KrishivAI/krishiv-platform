// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! JB1-6c: the loops `platformd` runs ([`loops`]) against a real engine: jobs a schedule starts succeed, fail after
//! their retry, and are cancelled while their statement runs.

use std::error::Error;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use axum::body::Body;
use axum::http::{Request, header};
use axum::{Extension, Router};
use krishiv_platform_api::access::{AccessCheck, CheckFuture, HoldsCheck, HoldsFuture};
use krishiv_platform_api::denials::Denials;
use krishiv_platform_api::{ApiRouter, Caller, FrameConfig, Listener, RouteEntry, RouteTable};
use krishiv_platform_collector::buffer::{Buffer, DEFAULT_CAPACITY};
use krishiv_platform_collector::run::{Collector, DEFAULT_BATCH_LINES, Step};
use krishiv_platform_computes::admission::Admission;
use krishiv_platform_computes::compute_api::{ComputeApi, ComputeRules};
use krishiv_platform_computes::settings::{IdleRange, WorkspaceDefaults};
use krishiv_platform_computes::sizes::SizeList;
use krishiv_platform_computes::statement_api::ConnectEngine;
use krishiv_platform_engine_client::TlsMaterial;
use krishiv_platform_identity::authority::ROLE_STATEMENTS;
use krishiv_platform_jobs::jobs::{Jobs, job_entries, mount_jobs};
use krishiv_platform_jobs::runs::{mount_runs, run_entries};
use krishiv_platform_records::serve::{InProcess, IngestService};
use krishiv_platform_records::write::Member;
use krishiv_platform_telemetry::metrics::Metrics;
use krishiv_platform_types::clock::{Clock, SystemClock};
use krishiv_platform_types::{JobId, PersonId, PlatformId as _, RunId, WorkspaceId};
use serde_json::{Value, json};
use tower::ServiceExt as _;
use uuid::Uuid;

use super::writes::{holds, lab_with_a_writer};
use super::{LONG, Lab, MEMBER, TestResult};
use crate::computes_mount::RoleComputes;
use crate::job_loops::loops;

/// Everyone may everything: what a caller may do on a job is the jobs module's own test. The run's access to its
/// compute and tables is the real decision's.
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

impl HoldsCheck for Allow {
    fn holds<'a>(
        &'a self,
        _caller: &'a Caller,
        _verb: &'static str,
        _resource_kind: &'static str,
        _params: &'a [(String, String)],
    ) -> HoldsFuture<'a> {
        Box::pin(async { Ok(true) })
    }
}

/// The job routes as `who`.
fn routes(lab: &Lab, who: Uuid, metrics: &Arc<Metrics>) -> Result<Router, Box<dyn Error>> {
    let mut entries = job_entries();
    entries.extend(run_entries());
    let table = RouteTable::new(entries).map_err(|p| format!("{p:?}"))?;
    let router = ApiRouter::new(table, Listener::Public)
        .access(Arc::new(Allow))
        .authenticate(Extension(Caller {
            org_id: lab.org,
            principal_id: who,
        }))
        .denials(Denials::new(lab.db.store.clone(), Arc::new(SystemClock)));
    let jobs = Jobs::new(lab.db.store.clone(), Arc::new(Allow), Arc::clone(metrics));
    let router = mount_runs(mount_jobs(router, &jobs)?, &jobs)?;
    Ok(router.finish((), FrameConfig::default())?)
}

async fn post(app: &Router, path: &str, body: Option<Value>) -> Result<Value, Box<dyn Error>> {
    let request = Request::builder().method("POST").uri(path);
    let request = match body {
        Some(body) => request
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(serde_json::to_vec(&body)?))?,
        None => request.body(Body::empty())?,
    };
    let response = app.clone().oneshot(request).await?;
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20).await?;
    if !status.is_success() {
        return Err(format!("{path}: {status} {}", String::from_utf8_lossy(&bytes)).into());
    }
    Ok(serde_json::from_slice(&bytes)?)
}

/// A job of one SQL task, on a schedule whose time has come.
async fn due_job(lab: &Lab, app: &Router, name: &str, compute: &str, task: Value) -> TestResult {
    let mut task = task;
    task["key"] = json!("t");
    task["kind"] = json!("sql");
    let job = json!({
        "name": name,
        "definition": {
            "tasks": [task],
            "compute": format!("shared:{compute}"),
            "triggers": [{"kind": "cron", "expression": "0 0 1 1 *", "time_zone": "Europe/Berlin"}],
        }
    });
    let jobs = format!("/api/v1/w/{}/jobs", WorkspaceId::from_uuid(lab.ws));
    post(app, &jobs, Some(job)).await?;
    let mut tx = lab.db.store.workspace(lab.org, lab.ws).await?;
    let due = sqlx::query(
        "UPDATE job_triggers t SET next_fire_at = now() FROM jobs j WHERE t.job_id = j.id AND j.name = $1",
    )
    .bind(name)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    assert_eq!(due.rows_affected(), 1);
    Ok(())
}

/// The run of `name`'s schedule, its state and its attempts, once `done` says so.
async fn run_of(
    lab: &Lab,
    name: &str,
    done: impl Fn(&str) -> bool,
) -> Result<(Uuid, String, i64), Box<dyn Error>> {
    let mut last = None;
    let waited = tokio::time::timeout(LONG * 2, async {
        loop {
            let mut tx = lab.db.store.workspace(lab.org, lab.ws).await?;
            let run: Option<(Uuid, String, String, i64)> = sqlx::query_as(
                "SELECT r.id, r.state, r.trigger_kind, (SELECT count(*) FROM task_attempts a WHERE a.run_id = r.id) \
                 FROM runs r WHERE r.job_name = $1",
            )
            .bind(name)
            .fetch_optional(&mut *tx)
            .await?;
            tx.rollback().await?;
            if let Some((id, state, trigger, attempts)) = &run {
                assert_eq!(trigger, "cron", "{name}");
                if done(state) {
                    return Ok::<_, Box<dyn Error>>((*id, state.clone(), *attempts));
                }
            }
            last = run;
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await;
    match waited {
        Ok(run) => run,
        Err(_) => Err(format!("{name}: still {last:?}\n{}", lab.log()).into()),
    }
}

fn over(state: &str) -> bool {
    matches!(state, "succeeded" | "failed" | "cancelled")
}

/// The member's event file, read by its collector into records ingest, ends the query of `run`'s statement on a row
/// that names the job: what usage reads.
async fn metered(lab: &Lab, run: Uuid, who: Uuid) -> TestResult {
    let mut tx = lab.db.store.workspace(lab.org, lab.ws).await?;
    let (compute,): (Uuid,) =
        sqlx::query_as("SELECT compute_id FROM compute_members WHERE org_id = $1 AND workspace_id = $2 AND id = $3")
            .bind(lab.org)
            .bind(lab.ws)
            .bind(lab.member)
            .fetch_one(&mut *tx)
            .await?;
    let (job_id,): (Uuid,) = sqlx::query_as(
        "SELECT job_id FROM runs WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
    )
    .bind(lab.org)
    .bind(lab.ws)
    .bind(run)
    .fetch_one(&mut *tx)
    .await?;
    tx.rollback().await?;

    let member = Member {
        org_id: lab.org,
        workspace_id: lab.ws,
        compute_id: compute.to_string(),
        member_id: lab.member.to_string(),
    };
    let service = IngestService::new(lab.db.store.clone(), Arc::default());
    let post = InProcess::new(service, member, tokio::runtime::Handle::current());
    let buffer = Buffer::open(lab.base.0.join("records.buffer"), DEFAULT_CAPACITY)?;
    let prefix = lab.base.0.join("engine/events/ev");
    let mut collector = Collector::new(prefix, buffer, post, DEFAULT_BATCH_LINES);
    tokio::task::spawn_blocking(move || {
        for _ in 0..100 {
            let now = jiff::Timestamp::now().as_microsecond();
            match collector.finish(now).map_err(|e| e.to_string())? {
                Step::Finished => return Ok(()),
                Step::Retry { .. } => std::thread::sleep(Duration::from_millis(100)),
                _ => {}
            }
        }
        Err("the event file was not read to its end".to_owned())
    })
    .await??;

    let mut tx = lab.db.store.workspace(lab.org, lab.ws).await?;
    // `ended_by = 'engine'` shows that the engine's events reached the row, not only the platform's cleanup; usage
    // charges the job only where the query ran as the run's run-as principal.
    type Metered = (
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
    );
    let rows: Vec<Metered> = sqlx::query_as(
        "SELECT h.job_id, h.task_key, h.principal_id, l.ended_by FROM query_history h \
         JOIN query_live l USING (org_id, workspace_id, compute_id, session_id, query_id) \
         WHERE h.org_id = $1 AND h.workspace_id = $2 AND h.job_run_id = $3",
    )
    .bind(lab.org)
    .bind(lab.ws)
    .bind(RunId::from_uuid(run).to_string())
    .fetch_all(&mut *tx)
    .await?;
    tx.rollback().await?;
    let job = JobId::from_uuid(job_id).to_string();
    let run_as = Some(PersonId::from_uuid(who).to_string());
    assert_eq!(
        rows,
        [(
            Some(job),
            Some("t".to_owned()),
            run_as,
            Some("engine".to_owned())
        )]
    );
    Ok(())
}

#[tokio::test]
#[ignore = "needs a krishiv binary of 0.4.0 or later (KRISHIV_PLATFORM_TEST_ENGINE)"]
async fn scheduled_jobs_succeed_fail_after_a_retry_and_are_cancelled() -> TestResult {
    let (lab, ben) = lab_with_a_writer().await?;
    let mut tx = lab.db.store.workspace(lab.org, lab.ws).await?;
    let (compute, name): (Uuid, String) =
        sqlx::query_as("UPDATE computes SET desired_state = 'running' RETURNING id, name")
            .fetch_one(&mut *tx)
            .await?;
    sqlx::query(
        "INSERT INTO compute_claims (org_id, workspace_id, compute_id) VALUES ($1, $2, $3)",
    )
    .bind(lab.org)
    .bind(lab.ws)
    .bind(compute)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO compute_members (org_id, workspace_id, id, compute_id, size, state, start_cause, \
         accepts_new, address) VALUES ($1, $2, $3, $4, 'small', 'running', 'start', true, $5)",
    )
    .bind(lab.org)
    .bind(lab.ws)
    .bind(lab.member)
    .bind(compute)
    .bind(lab.server.address.to_string())
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    lab.grant(ben, "RUN", "compute", &name).await?;

    let program = lab
        .authority
        .issue_program(ROLE_STATEMENTS, SystemTime::now())?;
    let tls = TlsMaterial {
        ca_pem: lab.authority.root_pem().to_owned(),
        cert_pem: program.chain_pem.clone(),
        key_pem: program.key_pem.clone(),
        domain: MEMBER.to_owned(),
    };
    let engine = ConnectEngine::new(Arc::new(move |_| Ok(tls.clone())), Duration::from_secs(1));
    let rules = ComputeRules {
        sizes: SizeList::open_default(),
        idle: IdleRange::up_to(86_400)?,
        idle_defaults: WorkspaceDefaults::default(),
        engines: None,
        backends: vec!["local".to_owned()],
        spark_version: "4.1".to_owned(),
        // No compute is created here.
        label: String::new,
        admission: Admission::default(),
    };
    let access = Arc::new(RoleComputes::new(lab.db.store.clone()));
    let computes = ComputeApi::new(lab.db.store.clone(), access, rules);
    let clock: Arc<dyn Clock> = Arc::new(SystemClock);
    let metrics = Arc::new(Metrics::new());
    let pipelines = crate::pipelines_mount::pipelines(&lab.db.store, None, None);
    let scheduler = loops(
        &lab.db.store,
        &computes,
        &clock,
        &metrics,
        engine,
        crate::job_loops::Runners {
            logs: None,
            sandboxes: None,
            pipelines,
            volume_loads: None,
        },
    );
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let serving = tokio::spawn(scheduler.serve(async {
        let _ = stopped.await;
    }));

    let app = routes(&lab, ben, &metrics)?;
    due_job(
        &lab,
        &app,
        "writes",
        &name,
        json!({"statements": ["INSERT INTO lab.n.t VALUES (1)"]}),
    )
    .await?;
    let (written, state, attempts) = run_of(&lab, "writes", over).await?;
    assert_eq!(
        (state.as_str(), attempts),
        ("succeeded", 1),
        "{}",
        lab.log()
    );
    holds(&lab, ben, &[1]).await?;
    metered(&lab, written, ben).await?;

    due_job(
        &lab,
        &app,
        "fails",
        &name,
        json!({"statements": ["SELECT assert_true(false)"], "retries": 1, "retry_backoff_seconds": 1}),
    )
    .await?;
    let (_, state, attempts) = run_of(&lab, "fails", over).await?;
    assert_eq!((state.as_str(), attempts), ("failed", 2), "{}", lab.log());

    due_job(
        &lab,
        &app,
        "endless",
        &name,
        json!({"statements": ["SELECT assert_true(sum(id % 7) < 0) FROM range(1000000000000)"]}),
    )
    .await?;
    let (run, state, _) = run_of(&lab, "endless", |s| s != "queued").await?;
    assert_eq!(state, "running", "{}", lab.log());
    // Long enough for the statement to reach the engine.
    tokio::time::sleep(Duration::from_secs(3)).await;
    let cancel = format!(
        "/api/v1/w/{}/runs/{}:cancel",
        WorkspaceId::from_uuid(lab.ws),
        RunId::from_uuid(run)
    );
    post(&app, &cancel, None).await?;
    let (_, state, attempts) = run_of(&lab, "endless", over).await?;
    assert_eq!(
        (state.as_str(), attempts),
        ("cancelled", 1),
        "{}",
        lab.log()
    );

    let _ = stop.send(());
    tokio::time::timeout(LONG, serving).await??;
    // The member still answers: the cancelled statement holds nothing another one needs.
    holds(&lab, ben, &[1]).await
}
