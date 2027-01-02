// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What the pipeline routes ask of the installation: the folder a workspace's own pipelines keep their state in, and
//! the loop that sweeps their deploys and the runs their jobs left.

use std::sync::Arc;
use std::time::Duration;

use jiff::Timestamp;
use krishiv_platform_access::decide::RoleCheck;
use krishiv_platform_api::lineage::NoCopies;
use krishiv_platform_api::{Caller, Metrics};
use krishiv_platform_catalog::iceberg::routes::IcebergState;
use krishiv_platform_computes::compute_api::MemberAdmin;
use krishiv_platform_jobs::cron::Schedule;
use krishiv_platform_jobs::jobs::Jobs;
use krishiv_platform_pipelines::seams::{Calendar, SeamFuture, Storage};
use krishiv_platform_pipelines::storage::StorageUri;
use krishiv_platform_pipelines::{Pipelines, Supervisor};
use krishiv_platform_records::lineage::Lineage;
use krishiv_platform_store::{Store, TenantTx};
use krishiv_platform_types::clock::Clock;
use krishiv_platform_types::log::Cause;
use krishiv_platform_types::{ApiError, ErrorCode};
use uuid::Uuid;

use crate::install_authority::InstallAuthority;
use crate::job_grants::HeldOnJobs;
use crate::log_text::log_error;
use crate::managed::StorageRoot;
use crate::pipeline_engine::PipelineEngine;
use crate::pipeline_runs::{EngineRuns, JobQueue};
use crate::pipeline_sources::CatalogSources;
use crate::pipeline_tables::CatalogTables;
use crate::pipeline_watch::Followed;
use crate::serve::log;

/// How long the sweep waits between two looks.
const SWEEP_EVERY: Duration = Duration::from_mins(1);

/// How many looks of the sweep lie between two counts of the datasets' use.
const COUNT_EVERY: u32 = 15;

/// How long the pass over the triggers waits between two looks.
const TRIGGERS_EVERY: Duration = Duration::from_secs(15);

/// How long the pass over the continuous pipelines waits between two looks.
const SUPERVISE_EVERY: Duration = Duration::from_secs(5);

/// How long a deploy may stand still before the sweep takes it up. One that runs holds its lock, whatever its age.
const DEPLOY_IDLE: Duration = Duration::from_mins(2);

/// Sweeps the pipelines' deploys, and the runs whose job run is over, until `stop`.
pub(crate) async fn sweep_deploys(pipelines: Pipelines, stop: impl Future<Output = ()> + Send) {
    tokio::pin!(stop);
    let work = async {
        let mut look = 0_u32;
        loop {
            match pipelines.sweep(DEPLOY_IDLE).await {
                Ok(swept) => {
                    if swept.finished > 0 || swept.diverged > 0 {
                        log(
                            "pipeline_deploys_swept",
                            &format!("finished {}, diverged {}", swept.finished, swept.diverged),
                        );
                    }
                    for (pipeline, why) in &swept.skipped {
                        log("pipeline_deploy_not_settled", &format!("{pipeline}: {why}"));
                    }
                }
                Err(e) => log_error("pipeline_deploy_sweep_failed", None, &e),
            }
            match pipelines.trim_events().await {
                Ok(0) => {}
                Ok(removed) => log("pipeline_events_trimmed", &format!("removed {removed}")),
                Err(e) => log_error("pipeline_event_trim_failed", None, &e),
            }
            match pipelines.trim_runs().await {
                Ok(0) => {}
                Ok(removed) => log("pipeline_runs_trimmed", &format!("removed {removed}")),
                Err(e) => log_error("pipeline_run_trim_failed", None, &e),
            }
            match pipelines.end_left_runs().await {
                Ok(left) => {
                    if left.ended > 0 {
                        log("pipeline_runs_ended", &format!("ended {}", left.ended));
                    }
                    for (job_run, why) in &left.skipped {
                        log("pipeline_run_not_ended", &format!("{job_run}: {why}"));
                    }
                }
                Err(e) => log_error("pipeline_run_sweep_failed", None, &e),
            }
            match pipelines.tell_left_lineage().await {
                Ok(told) => {
                    for (run, why) in &told.skipped {
                        log("pipeline_lineage_not_told", &format!("{run}: {why}"));
                    }
                }
                Err(e) => log_error("pipeline_lineage_pass_failed", None, &e),
            }
            if look.is_multiple_of(COUNT_EVERY) {
                count_use(&pipelines).await;
            }
            look = look.wrapping_add(1);
            tokio::time::sleep(SWEEP_EVERY).await;
        }
    };
    let triggers = async {
        loop {
            match pipelines.fire_triggers().await {
                Ok(fired) => {
                    if fired.started > 0 {
                        log(
                            "pipeline_triggers_fired",
                            &format!("started {}", fired.started),
                        );
                    }
                    for (pipeline, why) in &fired.skipped {
                        log("pipeline_trigger_not_fired", &format!("{pipeline}: {why}"));
                    }
                }
                Err(e) => log_error("pipeline_trigger_pass_failed", None, &e),
            }
            tokio::time::sleep(TRIGGERS_EVERY).await;
        }
    };
    let continuous = async {
        let mut supervisor = Supervisor::new(pipelines.clone());
        loop {
            match supervisor.pass().await {
                Ok(news) => {
                    for (pipeline, why) in &news {
                        log("pipeline_supervised", &format!("{pipeline}: {why}"));
                    }
                }
                Err(e) => log_error("pipeline_supervisor_pass_failed", None, &e),
            }
            tokio::time::sleep(SUPERVISE_EVERY).await;
        }
    };
    // Apart from the sweep, which waits for engines: a schedule does not.
    tokio::select! {
        () = &mut stop => {}
        () = work => {}
        () = triggers => {}
        () = continuous => {}
    }
}

/// What the event triggers may follow. It reads jobs as the job routes do; it counts and runs nothing.
pub(crate) fn followed(store: &Store) -> Followed {
    let jobs = Jobs::new(
        store.clone(),
        Arc::new(RoleCheck::new(store.clone())),
        Arc::new(Metrics::new()),
    )
    .with_grants(Arc::new(HeldOnJobs(store.clone())));
    Followed::new(store.clone(), jobs)
}

/// Counts the use of the materialized views and streaming tables once.
async fn count_use(pipelines: &Pipelines) {
    match pipelines.roll_usage().await {
        Ok(rolled) => {
            for (workspace, why) in &rolled.skipped {
                log("dataset_use_not_counted", &format!("{workspace}: {why}"));
            }
        }
        Err(e) => log_error("dataset_use_count_failed", None, &e),
    }
}

/// The pipeline routes' state over this process's modules.
///
/// `members` opens the calls to the engines that carry the runs out; `None` refuses every run.
pub(crate) fn pipelines(
    store: &Store,
    root: Option<&StorageRoot>,
    members: Option<&Arc<dyn MemberAdmin>>,
    clock: &Arc<dyn Clock>,
) -> Pipelines {
    let pipelines = Pipelines::new(
        store.clone(),
        Arc::new(RoleCheck::new(store.clone())),
        Arc::new(ManagedFolders(root.map(|root| root.url().to_owned()))),
    )
    .with_events(
        Arc::new(followed(store)),
        Arc::new(crate::JobVolumes::new(store.clone())),
    );
    match members {
        Some(members) => pipelines.with_runs(
            Arc::new(EngineRuns::new(
                store.clone(),
                Arc::clone(members),
                Arc::clone(clock),
            )),
            Arc::new(JobQueue),
            // No pipeline is a copy of another yet.
            Arc::new(Lineage::new(Arc::new(NoCopies))),
        ),
        None => pipelines,
    }
    .with_calendar(Arc::new(JobCalendar))
}

/// `pipelines` with the engines of the computes to check and deploy with, and the catalog of `state` for their sources
/// and tables.
pub(crate) fn with_engine(
    pipelines: Pipelines,
    store: &Store,
    clock: &Arc<dyn Clock>,
    authority: &Arc<InstallAuthority>,
    state: &IcebergState,
) -> Pipelines {
    pipelines.with_deploy(
        Arc::new(PipelineEngine::new(
            store.clone(),
            Arc::clone(clock),
            Arc::clone(authority),
        )),
        Arc::new(CatalogSources::new(state.clone())),
        Arc::new(CatalogTables::new(store.clone(), state.clone())),
    )
}

/// The schedules of pipelines, read as those of jobs are.
struct JobCalendar;

impl Calendar for JobCalendar {
    fn next(
        &self,
        expression: &str,
        time_zone: &str,
        after: Timestamp,
    ) -> Result<Option<Timestamp>, String> {
        let schedule = Schedule::parse(expression, time_zone).map_err(|e| e.to_string())?;
        Ok(schedule.next_after(after).map(|fire| fire.at))
    }
}

/// The installation's managed storage, by the address of its root; it ends in `/`.
struct ManagedFolders(Option<String>);

/// The folder of workspace `workspace`'s own pipelines under the storage root `root`, which ends in `/`.
pub(crate) fn pipelines_folder(root: &str, org: Uuid, workspace: Uuid) -> String {
    format!("{root}o/{org}/w/{workspace}/_pipelines")
}

impl Storage for ManagedFolders {
    fn managed(&self, org: Uuid, workspace: Uuid) -> Result<Option<StorageUri>, ApiError> {
        self.0
            .as_ref()
            .map(|root| StorageUri::parse(&pipelines_folder(root, org, workspace)))
            .transpose()
            .map_err(|problem| {
                ApiError::new(ErrorCode::Internal, "Something went wrong on our side.")
                    .with_cause(Cause::new("the managed storage root ").cause(&problem.0.into()))
            })
    }

    /// Nobody may: the installation has no external locations yet.
    fn may_keep<'a>(
        &'a self,
        _tx: &'a mut TenantTx,
        _caller: &'a Caller,
        _workspace: Uuid,
        _folder: &'a StorageUri,
    ) -> SeamFuture<'a, bool> {
        Box::pin(async { Ok(false) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ORG: Uuid = Uuid::from_u128(1);
    const WORKSPACE: Uuid = Uuid::from_u128(2);

    fn managed(root: Option<&str>) -> Result<Option<String>, ApiError> {
        Ok(ManagedFolders(root.map(str::to_owned))
            .managed(ORG, WORKSPACE)?
            .map(|folder| folder.as_str().to_owned()))
    }

    #[test]
    fn a_workspace_keeps_its_pipelines_under_its_own_folder() -> Result<(), String> {
        for root in ["s3://lake/prod/", "file:///var/lib/krishiv/lake/"] {
            let root = StorageRoot::parse(root)?;
            assert_eq!(
                managed(Some(root.url())).map_err(|e| e.message().to_owned())?,
                Some(format!("{}o/{ORG}/w/{WORKSPACE}/_pipelines", root.url()))
            );
        }
        Ok(())
    }

    #[test]
    fn an_installation_without_managed_storage_has_no_folder() {
        assert!(matches!(managed(None), Ok(None)));
    }

    #[test]
    fn a_root_that_is_no_folder_is_our_error_and_is_not_repeated() -> Result<(), &'static str> {
        let refused = managed(Some("gs://secret-lake/"))
            .err()
            .ok_or("a root of an unknown kind")?;
        assert_eq!(refused.message(), "Something went wrong on our side.");
        Ok(())
    }
}
