// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Jobs, their runs, projects and pipelines.

use std::sync::Arc;

use krishiv_platform_access::decide::RoleCheck;
use krishiv_platform_api::{ApiRouter, Metrics, RouteEntry};
use krishiv_platform_computes::sizes::SizeList;
use krishiv_platform_jobs::jobs::Jobs;
use krishiv_platform_jobs::logs::{FollowLimits, RunLogs};
use krishiv_platform_jobs::task_log::LogStore;
use krishiv_platform_pipelines::Pipelines;
use krishiv_platform_projects::apply::Apply;
use krishiv_platform_projects::room::Limits;
use krishiv_platform_projects::routes::{Projects, mount_projects, project_entries};
use krishiv_platform_store::Store;

use crate::job_grants::HeldOnJobs;
use crate::job_python::PythonLaunch;
use crate::mounts::PublicState;
use crate::serve::sizes::size_rates;
use crate::serve::{ServeError, log};
use crate::volume_files::VolumeStore;

/// The entries of jobs, pipelines and projects.
pub(in crate::serve) fn entries() -> Vec<&'static RouteEntry> {
    let mut entries = Vec::new();
    entries.extend(krishiv_platform_jobs::entries());
    entries.extend(krishiv_platform_pipelines::entries());
    entries.extend(project_entries());
    entries
}

/// Mounts the pipelines' routes.
pub(in crate::serve) fn mount_pipelines(
    router: ApiRouter<PublicState>,
    pipelines: &Pipelines,
) -> Result<ApiRouter<PublicState>, ServeError> {
    Ok(krishiv_platform_pipelines::mount(router, pipelines)?)
}

/// Mounts the jobs', their runs' and the projects' routes; the run logs are also the job loops'.
pub(in crate::serve) fn mount(
    router: ApiRouter<PublicState>,
    store: &Store,
    metrics: &Arc<Metrics>,
    task_logs: Option<Arc<dyn LogStore>>,
    sizes: &SizeList,
    volumes: Option<&VolumeStore>,
) -> Result<(ApiRouter<PublicState>, RunLogs), ServeError> {
    let jobs = Jobs::new(
        store.clone(),
        Arc::new(RoleCheck::new(store.clone())),
        Arc::clone(metrics),
    )
    .rates(size_rates(sizes))
    .currency(sizes.currency())
    .with_volumes(Arc::new(crate::JobVolumes::new(store.clone())))
    .with_files(Arc::new(PythonLaunch::new(store, volumes)))
    .with_grants(Arc::new(HeldOnJobs(store.clone())));
    let run_logs = RunLogs::new(jobs.clone(), task_logs, FollowLimits::default());
    let router = krishiv_platform_jobs::mount(router, &jobs, &run_logs)?;
    // Project deployments. No module brings a kind of object yet, so a plan that declares a resource is refused.
    let projects = Projects::new(
        store.clone(),
        Arc::new(RoleCheck::new(store.clone())),
        Limits::default(),
    );
    Ok((mount_projects(router, &projects)?, run_logs))
}

/// The loop that applies the project deployments, with the kinds of object the modules bring: none yet.
pub(in crate::serve) fn project_apply(store: &Store) -> Apply {
    Apply::new(
        store.clone(),
        Arc::new(RoleCheck::new(store.clone())),
        [],
        Arc::new(|deployment, error| log("project_apply", &format!("{deployment}: {error:?}"))),
    )
}
