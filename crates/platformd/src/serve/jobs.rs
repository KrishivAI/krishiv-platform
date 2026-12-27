// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The loops that run the jobs.

use std::sync::Arc;

use krishiv_platform_api::Metrics;
use krishiv_platform_computes::compute_api::ComputeApi;
use krishiv_platform_jobs::task_log::LogStore;
use krishiv_platform_store::Store;
use krishiv_platform_types::clock::Clock;

use super::config::ServeConfig;
use super::log;
use crate::install_authority::InstallAuthority;
use crate::job_container::{ContainerLaunch, SandboxSlot};
use crate::job_loops::{Containers, JobLoops};

/// The loops that run the jobs, with the compute loop's settings and an authority; `None` without either.
pub(super) fn job_loops(
    config: &ServeConfig,
    store: &Store,
    authority: Option<&Arc<InstallAuthority>>,
    computes: &ComputeApi,
    clock: &Arc<dyn Clock>,
    metrics: &Arc<Metrics>,
    logs: Option<Arc<dyn LogStore>>,
    sandboxes: &SandboxSlot,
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
            containers: config.sandboxes.is_some().then(|| Containers {
                sandboxes: sandboxes.clone(),
                launch: ContainerLaunch::new(&config.jobs.container_images),
            }),
        }),
        _ => {
            log("job_loops", "not started: a run stays queued");
            None
        }
    }
}
