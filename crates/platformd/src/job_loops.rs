// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The job scheduler's loops ([`Loops`]) in `platformd`, with the runners of SQL tasks ([`SqlRunner`]), child runs and
//! `python` and `container` tasks ([`SandboxRunner`]; without sandbox settings each such attempt fails with the reason).
//!
//! They run only where a run can get a compute and a session: with the compute loop's settings and an install
//! authority (the same two the compute loop needs). Without them nothing claims a run and it stays queued. The
//! loops start once the statements certificate exists (after `platformd admin init`), and present it to the members
//! as the statement routes do ([`tls_source`]).
//!
//! Every copy of `platformd` runs them: a claim and every write of the attempt are fenced by the copy's id and the
//! claim's epoch, and a stopping copy gives its leases back.

use std::sync::Arc;

use krishiv_platform_access::decide::RoleCheck;
use krishiv_platform_api::sandboxes::SandboxService;
use krishiv_platform_computes::compute_api::ComputeApi;
use krishiv_platform_computes::statement_api::{ConnectEngine, ConnectSessions, KEEP_EVERY};
use krishiv_platform_jobs::dispatch::Failure;
use krishiv_platform_jobs::ingest_task::{IngestRunner, VolumeLoads};
use krishiv_platform_jobs::jobs::Jobs;
use krishiv_platform_jobs::loops::{Loops, Observe, Report, TaskRunner};
use krishiv_platform_jobs::model::TaskKind;
use krishiv_platform_jobs::outside_task::OutsideRunner;
use krishiv_platform_jobs::run_job_task::ChildRunRunner;
use krishiv_platform_jobs::sandbox_task::{SandboxRunner, TaskLaunch};
use krishiv_platform_jobs::scheduler::AttemptKey;
use krishiv_platform_jobs::sql_task::{SqlRunner, Timing};
use krishiv_platform_jobs::task_log::LogStore;
use krishiv_platform_pipelines::Pipelines;
use krishiv_platform_store::Store;
use krishiv_platform_telemetry::metrics::Metrics;
use krishiv_platform_types::clock::Clock;
use uuid::Uuid;

use crate::install_authority::InstallAuthority;
use crate::job_container::{ContainerLaunch, NoSandboxes, SandboxSlot};
use crate::job_grants::HeldOnJobs;
use crate::job_ingest::NoIngest;
use crate::job_placement::JobPlacement;
use crate::job_python::PythonLaunch;
use crate::log_text::log_error;
use crate::pipeline_runs::PipelineTask;
use crate::program_engine::{RETRY_AFTER, tls_source};
use crate::serve::log;
use crate::statement_access::DecisionStatements;

/// What the loops are made of.
pub(crate) struct JobLoops {
    /// The store.
    pub store: Store,
    /// The holder of the certificate that runs statements.
    pub authority: Arc<InstallAuthority>,
    /// The compute manager, which a run's compute is asked of.
    pub computes: ComputeApi,
    /// The time the access decisions and the placement use.
    pub clock: Arc<dyn Clock>,
    /// Counts what happens.
    pub metrics: Arc<Metrics>,
    /// Where the tasks' logs go; `None` without a store for the volumes.
    pub logs: Option<Arc<dyn LogStore>>,
    /// Where `python` and `container` tasks run; `None` without sandbox settings.
    pub sandboxes: Option<TaskSandboxes>,
    /// The pipelines, whose runs are tasks of jobs.
    pub pipelines: Pipelines,
    /// What `ingest` tasks load with; `None` where the computes do not read the volumes' files.
    pub volume_loads: Option<Arc<dyn VolumeLoads>>,
}

/// What the runners of `python` and `container` tasks are made of.
#[derive(Debug, Clone)]
pub(crate) struct TaskSandboxes {
    /// The sandbox manager, once it has started.
    pub manager: SandboxSlot,
    /// What runs in a `container` attempt's sandbox.
    pub container: ContainerLaunch,
    /// What runs in a `python` attempt's sandbox.
    pub python: PythonLaunch,
}

/// What the task runners are made of, beside the store and the compute.
pub(crate) struct Runners {
    /// Where the tasks' logs go.
    pub logs: Option<Arc<dyn LogStore>>,
    /// Where `python` and `container` tasks run.
    pub sandboxes: Option<TaskSandboxes>,
    /// The pipelines, whose runs are tasks of jobs.
    pub pipelines: Pipelines,
    /// What `ingest` tasks load with.
    pub volume_loads: Option<Arc<dyn VolumeLoads>>,
}

impl JobLoops {
    /// Runs the loops until `stop` ends.
    pub(crate) async fn run(self, stop: impl Future<Output = ()> + Send) {
        tokio::pin!(stop);
        let certificate = loop {
            match self.authority.statements_certificate().await {
                Ok(Some(certificate)) => break certificate,
                // None before `init`, which the authority logs.
                Ok(None) => {}
                Err(e) => log_error("job_loops_certificate", None, &e),
            }
            tokio::select! {
                () = &mut stop => return,
                () = tokio::time::sleep(RETRY_AFTER) => {}
            }
        };
        let engine = ConnectEngine::new(tls_source(certificate), KEEP_EVERY);
        log("job_loops", "running");
        loops(
            &self.store,
            &self.computes,
            &self.clock,
            &self.metrics,
            engine,
            Runners {
                logs: self.logs,
                sandboxes: self.sandboxes,
                pipelines: self.pipelines,
                volume_loads: self.volume_loads,
            },
        )
        .serve(stop)
        .await;
    }
}

/// The loops over `engine`, for one new copy id.
pub(crate) fn loops(
    store: &Store,
    computes: &ComputeApi,
    clock: &Arc<dyn Clock>,
    metrics: &Arc<Metrics>,
    engine: ConnectEngine,
    runners: Runners,
) -> Loops {
    let copy = Uuid::new_v4();
    let access = DecisionStatements::new(store.clone(), Arc::clone(clock));
    let sessions = ConnectSessions::new(store.clone(), engine, Arc::new(access));
    let runner = SqlRunner {
        store: store.clone(),
        copy,
        sessions: Arc::new(sessions),
        timing: Timing::default(),
        metrics: Arc::clone(metrics),
        logs: runners.logs.clone(),
    };
    let jobs = Jobs::new(
        store.clone(),
        Arc::new(RoleCheck::new(store.clone())),
        Arc::clone(metrics),
    )
    .with_grants(Arc::new(HeldOnJobs(store.clone())));
    let child_runs = ChildRunRunner::new(jobs, copy, Arc::clone(metrics));
    let pipeline_runs = OutsideRunner::new(
        store.clone(),
        Arc::new(PipelineTask(runners.pipelines)),
        copy,
        Arc::clone(metrics),
    );
    let volume_loads = runners
        .volume_loads
        .unwrap_or_else(|| Arc::new(NoIngest) as Arc<dyn VolumeLoads>);
    let ingests = IngestRunner::new(store.clone(), volume_loads, copy, Arc::clone(metrics));
    let mut task_runners: Vec<Arc<dyn TaskRunner>> = vec![
        Arc::new(runner),
        Arc::new(child_runs),
        Arc::new(pipeline_runs),
        Arc::new(ingests),
    ];
    // Without sandboxes the kinds keep a runner: an attempt that nothing claims would wait for ever.
    type Sandboxed = (
        Arc<dyn SandboxService>,
        [(TaskKind, Arc<dyn TaskLaunch>); 2],
    );
    let (manager, launches): Sandboxed = match runners.sandboxes {
        Some(sandboxes) => (
            Arc::new(sandboxes.manager),
            [
                (TaskKind::Container, Arc::new(sandboxes.container)),
                (TaskKind::Python, Arc::new(sandboxes.python)),
            ],
        ),
        None => (
            Arc::new(NoSandboxes),
            [
                (TaskKind::Container, Arc::new(NoSandboxes)),
                (TaskKind::Python, Arc::new(NoSandboxes)),
            ],
        ),
    };
    for (kind, launch) in launches {
        task_runners.push(Arc::new(SandboxRunner::new(
            kind,
            store.clone(),
            copy,
            Arc::clone(&manager),
            launch,
            Arc::clone(metrics),
            runners.logs.clone(),
        )));
    }
    Loops {
        // Without it, no file trigger of a saved job would ever fire.
        volumes: Arc::new(crate::JobVolumes::new(store.clone())),
        ..Loops::new(
            copy,
            store.clone(),
            Arc::new(JobPlacement::new(computes.clone(), Arc::clone(clock))),
            task_runners,
            observe(),
            Arc::clone(metrics),
        )
    }
}

/// Logs what failed. A pass that did its work says nothing; the metrics count it.
fn observe() -> Observe {
    Arc::new(|report| match report {
        Report::Trigger(Err(e)) => log_error("job_trigger_failed", None, e),
        Report::Trigger(Ok(pass)) => {
            for (key, e) in &pass.failed {
                log_error("job_trigger_failed", Some(&key.job_id.to_string()), e);
            }
        }
        Report::Dispatch(pass) => {
            for (holder, failure) in &pass.failed {
                let workspace = holder.workspace_id;
                match failure {
                    Failure::Store(e) => {
                        log_error("job_claim_failed", Some(&workspace.to_string()), e);
                    }
                    Failure::Placement { run_id, error } => {
                        log_error("job_placement_failed", Some(&run_id.to_string()), error);
                    }
                }
            }
            if let Some(e) = &pass.search_failed {
                log_error("job_dispatch_failed", None, e);
            }
        }
        Report::Reaper(pass) => {
            for (holder, e) in &pass.failed {
                log_error("job_reap_failed", Some(&holder.workspace_id.to_string()), e);
            }
            if let Some(e) = &pass.search_failed {
                log_error("job_reap_failed", None, e);
            }
        }
        Report::Sweeper(pass) => {
            for (run, e) in &pass.failed {
                log_error("job_timeout_failed", Some(&run.to_string()), e);
            }
            if let Some(e) = &pass.search_failed {
                log_error("job_timeout_failed", None, e);
            }
        }
        Report::Paused(pauses) => {
            for (job, e) in &pauses.failed {
                log_error("job_pause_failed", Some(&job.to_string()), e);
            }
            if let Some(e) = &pauses.search_failed {
                log_error("job_pause_failed", None, e);
            }
        }
        Report::Released(releases) => {
            for (run, e) in &releases.failed {
                log_error("job_compute_release_failed", Some(&run.to_string()), e);
            }
            if let Some(e) = &releases.search_failed {
                log_error("job_compute_release_failed", None, e);
            }
        }
        Report::Queries(queries) => {
            for (_, e) in &queries.failed {
                log_error("job_query_end_failed", None, e);
            }
            if let Some(e) = &queries.search_failed {
                log_error("job_query_end_failed", None, e);
            }
        }
        Report::Confirm(attempt, e) => log_attempt("job_confirm_failed", attempt, e),
        Report::Closed(attempt, e) => log_attempt("job_close_failed", attempt, e),
        Report::GiveBack(attempt, e) => log_attempt("job_give_back_failed", attempt, e),
        Report::Panicked(attempt, e) => log_attempt("job_task_panicked", attempt, e),
        Report::ClosePanicked(e) => log_error("job_close_panicked", None, e),
        Report::Owed(e) => log_error("job_owed_failed", None, e),
        Report::Waiting(e) => log_error("job_waiting_failed", None, e),
        Report::Lag(e) => log_error("job_trigger_lag_failed", None, e),
        Report::Backfill(e) => log_error("job_backfill_failed", None, e),
    })
}

fn log_attempt(event: &str, attempt: &AttemptKey, e: &(dyn std::error::Error + 'static)) {
    let context = format!("run {} task {}", attempt.run_id, attempt.task_key);
    log_error(event, Some(&context), e);
}
