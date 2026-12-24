// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The mounts of the jobs and the project deployments, and the loops that run the jobs.

use std::sync::Arc;

use krishiv_platform_access::decide::RoleCheck;
use krishiv_platform_api::{ApiRouter, Metrics};
use krishiv_platform_computes::compute_api::ComputeApi;
use krishiv_platform_jobs::jobs::Jobs;
use krishiv_platform_jobs::logs::{FollowLimits, RunLogs};
use krishiv_platform_jobs::task_log::LogStore;
use krishiv_platform_projects::room::Limits;
use krishiv_platform_projects::routes::{Projects, mount_projects};
use krishiv_platform_store::Store;
use krishiv_platform_types::clock::Clock;

use super::config::ServeConfig;
use super::{ServeError, log};
use crate::install_authority::InstallAuthority;
use crate::job_loops::JobLoops;
use crate::mounts;

/// The loops that run the jobs, with the compute loop's settings and an authority; `None` without either.
pub(super) fn job_loops(
    config: &ServeConfig,
    store: &Store,
    authority: Option<&Arc<InstallAuthority>>,
    computes: &ComputeApi,
    clock: &Arc<dyn Clock>,
    metrics: &Arc<Metrics>,
    logs: Option<Arc<dyn LogStore>>,
) -> Option<JobLoops> {
    // The jobs, their runs and their coming fires. `run` starts the loops that run them ([`job_loops`]).
    match (&config.computes, authority) {
        (Some(_), Some(authority)) => Some(JobLoops {
            store: store.clone(),
            authority: Arc::clone(authority),
            computes: computes.clone(),
            clock: Arc::clone(clock),
            metrics: Arc::clone(metrics),
            logs,
        }),
        _ => {
            log("job_loops", "not started: a run stays queued");
            None
        }
    }
}

/// Mounts the jobs' and the projects' routes. The second value is the task logs' route, whose open streams end when
/// the copy stops.
pub(super) fn job_routes(
    router: ApiRouter<mounts::PublicState>,
    store: &Store,
    metrics: &Arc<Metrics>,
    task_logs: Option<Arc<dyn LogStore>>,
) -> Result<(ApiRouter<mounts::PublicState>, RunLogs), ServeError> {
    let jobs = Jobs::new(
        store.clone(),
        Arc::new(RoleCheck::new(store.clone())),
        Arc::clone(metrics),
    );
    let run_logs = RunLogs::new(jobs.clone(), task_logs, FollowLimits::default());
    let router = krishiv_platform_jobs::mount(router, &jobs, &run_logs)?;
    // Project deployments. No module brings a kind of object yet, so a plan that declares a resource is refused.
    let projects = Projects::new(
        store.clone(),
        Arc::new(RoleCheck::new(store.clone())),
        Limits::default(),
    );
    let router = mount_projects(router, &projects)?;
    Ok((router, run_logs))
}
