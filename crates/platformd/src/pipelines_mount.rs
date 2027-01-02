// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What the pipeline routes ask of the installation: the folder a workspace's own pipelines keep their state in, the
//! catalog's trash for the schemas of their copies, and the loop that sweeps their deploys and the runs their jobs left
//! and ends old copies.

use std::sync::Arc;
use std::time::Duration;

use jiff::Timestamp;
use krishiv_platform_access::decide::RoleCheck;
use krishiv_platform_api::lineage::{IsCopyFuture, PipelineCopies};
use krishiv_platform_api::{Caller, Metrics, store_error};
use krishiv_platform_catalog::iceberg::routes::IcebergState;
use krishiv_platform_catalog::trash::OPEN_EDITION_PERIOD;
use krishiv_platform_catalog::{Trash, TrashError};
use krishiv_platform_computes::compute_api::MemberAdmin;
use krishiv_platform_jobs::cron::Schedule;
use krishiv_platform_jobs::jobs::Jobs;
use krishiv_platform_pipelines::seams::{Calendar, CopySchemas, SeamFuture, Storage};
use krishiv_platform_pipelines::storage::StorageUri;
use krishiv_platform_pipelines::{Pipelines, Supervisor};
use krishiv_platform_records::lineage::Lineage;
use krishiv_platform_store::{Store, TenantTx};
use krishiv_platform_types::clock::Clock;
use krishiv_platform_types::log::Cause;
use krishiv_platform_types::{ApiError, ErrorCode};
use sqlx::PgConnection;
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

/// Sweeps the pipelines' deploys, the runs whose job run is over and the copies past their date, until `stop`.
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
            end_copies(&pipelines).await;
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

/// One look for copies past their date.
async fn end_copies(pipelines: &Pipelines) {
    match pipelines.sweep_copies().await {
        Ok(swept) => {
            if !swept.ended.is_empty() {
                log(
                    "pipeline_copies_ended",
                    &format!("ended {}", swept.ended.len()),
                );
            }
            for (copy, why) in &swept.skipped {
                log("pipeline_copy_not_ended", &format!("{copy}: {why}"));
            }
        }
        Err(e) => log_error("pipeline_copy_sweep_failed", None, &e),
    }
}

/// The pipeline routes' state over this process's modules.
///
/// `members` opens the calls to the engines that carry the runs out; `None` refuses every run.
pub(crate) fn pipelines(
    store: &Store,
    root: Option<&StorageRoot>,
    members: Option<&Arc<dyn MemberAdmin>>,
) -> Pipelines {
    let pipelines = Pipelines::new(
        store.clone(),
        Arc::new(RoleCheck::new(store.clone())),
        Arc::new(ManagedFolders(root.map(|root| root.url().to_owned()))),
    )
    .with_copies(Arc::new(CatalogCopies(crate::trash::trash())))
    .with_events(
        Arc::new(followed(store)),
        Arc::new(crate::JobVolumes::new(store.clone())),
    );
    match members {
        Some(members) => pipelines.with_runs(
            Arc::new(EngineRuns::new(store.clone(), Arc::clone(members))),
            Arc::new(JobQueue),
            Arc::new(Lineage::new(Arc::new(MarkedCopies))),
        ),
        None => pipelines,
    }
    .with_calendar(Arc::new(JobCalendar))
}

/// Which pipelines are copies: their row says it.
#[derive(Debug, Clone, Copy)]
struct MarkedCopies;

impl PipelineCopies for MarkedCopies {
    fn is_copy<'a>(
        &'a self,
        conn: &'a mut PgConnection,
        workspace: Uuid,
        pipeline: Uuid,
    ) -> IsCopyFuture<'a> {
        Box::pin(async move {
            sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM pipelines WHERE workspace_id = $1 AND id = $2 AND copy_of IS NOT NULL)",
            )
            .bind(workspace)
            .bind(pipeline)
            .fetch_one(conn)
            .await
            .map_err(|e| store_error(e.into()))
        })
    }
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

/// The schemas of copies, in the catalog and its trash.
///
/// Every time is the transaction's own, so the schemas of a copy and its pipeline are deleted at the same moment. That
/// moment tells the schemas that went with the copy from one a person dropped before.
struct CatalogCopies(Trash);

impl CopySchemas for CatalogCopies {
    fn drop<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        copy: Uuid,
        by: Uuid,
    ) -> SeamFuture<'a, Vec<String>> {
        Box::pin(async move {
            let now = transaction_time(tx).await?;
            let schemas: Vec<(Uuid, String)> = sqlx::query_as(
                "SELECT id, name FROM schemas WHERE copy_of = $1 AND deleted_at IS NULL ORDER BY id",
            )
            .bind(copy)
            .fetch_all(&mut **tx)
            .await
            .map_err(|e| schema_refused(e.into()))?;
            let mut names = Vec::with_capacity(schemas.len());
            for (id, name) in schemas {
                self.0
                    .drop_schema(&mut *tx, id, true, by, now, OPEN_EDITION_PERIOD)
                    .await
                    .map_err(schema_refused)?;
                names.push(name);
            }
            Ok(names)
        })
    }

    fn restore<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        copy: Uuid,
        deleted_us: i64,
    ) -> SeamFuture<'a, Vec<String>> {
        Box::pin(async move {
            let now = transaction_time(tx).await?;
            let schemas: Vec<(Uuid, String)> = sqlx::query_as(
                "SELECT id, name FROM schemas WHERE copy_of = $1 AND purge_after > now() \
                 AND (extract(epoch FROM deleted_at) * 1000000)::bigint = $2 ORDER BY id",
            )
            .bind(copy)
            .bind(deleted_us)
            .fetch_all(&mut **tx)
            .await
            .map_err(|e| schema_refused(e.into()))?;
            let mut names = Vec::with_capacity(schemas.len());
            for (id, name) in schemas {
                self.0
                    .undrop_schema(&mut *tx, id, None, now)
                    .await
                    .map_err(schema_refused)?;
                names.push(name);
            }
            Ok(names)
        })
    }
}

/// The time every `now()` of the transaction gives.
async fn transaction_time(tx: &mut TenantTx) -> Result<Timestamp, ApiError> {
    let us: i64 = sqlx::query_scalar("SELECT (extract(epoch FROM now()) * 1000000)::bigint")
        .fetch_one(&mut **tx)
        .await
        .map_err(|e| schema_refused(e.into()))?;
    Timestamp::from_microsecond(us)
        .map_err(|_| internal(Cause::new("the time of a transaction is out of range")))
}

/// The answer to a copy whose schemas cannot go to the trash or come back.
fn schema_refused(e: TrashError) -> ApiError {
    match e {
        TrashError::NotFound => ApiError::new(
            ErrorCode::NotReady,
            "A schema of the copy is no longer where it was. Try again.",
        ),
        TrashError::NotEmpty(_) | TrashError::Conflict(_) => ApiError::new(
            ErrorCode::Conflict,
            "A schema of the copy cannot come back: its name is taken.",
        )
        .with_hint("Rename the schema that has the name, then try again."),
        TrashError::ParentInTrash(parent) => ApiError::new(
            ErrorCode::NotReady,
            format!("The {parent} of the copy's schemas is in the trash."),
        )
        .with_hint(format!("Undrop the {parent} first.")),
        TrashError::OverLimit {
            parent,
            what,
            limit,
        } => ApiError::new(
            ErrorCode::QuotaExceeded,
            format!("With the copy's schemas the {parent} would hold more than {limit} {what}."),
        ),
        TrashError::OverQuota(_) => ApiError::new(
            ErrorCode::QuotaExceeded,
            "With the copy's schemas a personal schema would pass its storage limit.",
        ),
        TrashError::Store(e) => store_error(e),
    }
}

fn internal(cause: Cause) -> ApiError {
    ApiError::new(ErrorCode::Internal, "Something went wrong on our side.").with_cause(cause)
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
    use std::error::Error;

    use krishiv_platform_testkit::TestDb;

    use super::*;

    type Fallible<T = ()> = Result<T, Box<dyn Error>>;

    /// A workspace with one catalog.
    struct Place {
        db: TestDb,
        org: Uuid,
        ws: Uuid,
        owner: Uuid,
        catalog: Uuid,
    }

    impl Place {
        async fn make() -> Fallible<Self> {
            let db = TestDb::new().await?;
            let (org, ws, owner) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
            let mut tx = db.store.organization(org).await?;
            sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, 'o', 'o')")
                .bind(org)
                .execute(&mut *tx)
                .await?;
            sqlx::query("INSERT INTO endpoint_labels (region, label) VALUES ('local', $1)")
                .bind(ws.to_string())
                .execute(&mut *tx)
                .await?;
            sqlx::query(
                "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region) \
                 VALUES ($1, $2, 'a', 'a', $2::text, 'local')",
            )
            .bind(org)
            .bind(ws)
            .execute(&mut *tx)
            .await?;
            sqlx::query(
                "INSERT INTO principals (org_id, id, kind, name, name_key) VALUES ($1, $2, 'service', 'p', 'p')",
            )
            .bind(org)
            .bind(owner)
            .execute(&mut *tx)
            .await?;
            tx.commit().await?;
            let mut tx = db.store.workspace(org, ws).await?;
            let catalog = sqlx::query_scalar(
                "INSERT INTO catalogs (org_id, workspace_id, id, name, name_key, kind, owner_id, created_by) \
                 VALUES ($1, $2, gen_random_uuid(), 'main', 'main', 'managed', $3, $3) RETURNING id",
            )
            .bind(org)
            .bind(ws)
            .bind(owner)
            .fetch_one(&mut *tx)
            .await?;
            tx.commit().await?;
            Ok(Self {
                db,
                org,
                ws,
                owner,
                catalog,
            })
        }

        async fn schema(&self, name: &str, copy: Option<Uuid>) -> Fallible {
            let mut tx = self.db.store.workspace(self.org, self.ws).await?;
            sqlx::query(
                "INSERT INTO schemas (org_id, workspace_id, id, catalog_id, name, name_key, owner_id, created_by, \
                                      copy_of) \
                 VALUES ($1, $2, gen_random_uuid(), $3, $4, $4, $5, $5, $6)",
            )
            .bind(self.org)
            .bind(self.ws)
            .bind(self.catalog)
            .bind(name)
            .bind(self.owner)
            .bind(copy)
            .execute(&mut *tx)
            .await?;
            tx.commit().await?;
            Ok(())
        }

        /// Drops the live schemas of `copy`: their names, sorted, and when.
        async fn dropped(&self, copy: Uuid) -> Fallible<(Vec<String>, i64)> {
            let mut tx = self.db.store.workspace(self.org, self.ws).await?;
            let mut names = CatalogCopies(Trash::default())
                .drop(&mut tx, copy, self.owner)
                .await?;
            let at = transaction_time(&mut tx).await?.as_microsecond();
            tx.commit().await?;
            names.sort();
            Ok((names, at))
        }

        async fn restored(&self, copy: Uuid, deleted_us: i64) -> Fallible<Vec<String>> {
            let mut tx = self.db.store.workspace(self.org, self.ws).await?;
            let mut names = CatalogCopies(Trash::default())
                .restore(&mut tx, copy, deleted_us)
                .await?;
            tx.commit().await?;
            names.sort();
            Ok(names)
        }

        async fn live(&self) -> Fallible<Vec<String>> {
            let mut tx = self.db.store.workspace(self.org, self.ws).await?;
            Ok(sqlx::query_scalar(
                "SELECT name FROM schemas WHERE deleted_at IS NULL ORDER BY name",
            )
            .fetch_all(&mut *tx)
            .await?)
        }
    }

    #[tokio::test]
    async fn a_copy_takes_only_its_own_schemas_and_brings_back_what_went_with_it() -> Fallible {
        let place = Place::make().await?;
        let (copy, other) = (Uuid::new_v4(), Uuid::new_v4());
        place.schema("sales", None).await?;
        place.schema("sales_lena", Some(other)).await?;
        place.schema("early", Some(copy)).await?;
        let (names, earlier) = place.dropped(copy).await?;
        assert_eq!(names, ["early"]);

        place.schema("raw_ravi", Some(copy)).await?;
        place.schema("sales_ravi", Some(copy)).await?;
        let (names, at) = place.dropped(copy).await?;
        assert_eq!(names, ["raw_ravi", "sales_ravi"]);
        assert!(earlier < at);
        assert_eq!(place.live().await?, ["sales", "sales_lena"]);

        assert_eq!(place.restored(other, at).await?, Vec::<String>::new());
        assert_eq!(
            place.restored(copy, at).await?,
            ["raw_ravi", "sales_ravi"],
            "a schema that was dropped before the copy stays in the trash"
        );
        assert_eq!(
            place.live().await?,
            ["raw_ravi", "sales", "sales_lena", "sales_ravi"]
        );
        Ok(())
    }

    #[tokio::test]
    async fn only_a_marked_pipeline_of_the_workspace_is_a_copy() -> Fallible {
        let place = Place::make().await?;
        let mut tx = place.db.store.workspace(place.org, place.ws).await?;
        for (ws, pipeline) in [(place.ws, Uuid::new_v4()), (Uuid::new_v4(), Uuid::new_v4())] {
            assert!(!MarkedCopies.is_copy(&mut tx, ws, pipeline).await?);
        }
        let (source, copy) = (Uuid::new_v4(), Uuid::new_v4());
        // Not committed: a pipeline without its version is no whole one.
        for (id, of) in [(source, None), (copy, Some(source))] {
            sqlx::query(
                "INSERT INTO pipelines (org_id, workspace_id, id, name, name_key, owner_principal, storage_uri, \
                                        current_version_id, created_by, copy_of, copy_kind, copy_label, \
                                        base_version, selection, copied_at, last_update_at, expires_at) \
                 SELECT $1, $2, $3, $3::text, $3::text, $4, 'file:///' || $3::text, $3, $4, $5, \
                        CASE WHEN c THEN 'per_user' END, CASE WHEN c THEN 'asha' END, CASE WHEN c THEN $3 END, \
                        CASE WHEN c THEN '{}'::jsonb END, CASE WHEN c THEN now() END, \
                        CASE WHEN c THEN now() END, CASE WHEN c THEN now() END \
                 FROM (SELECT $5::uuid IS NOT NULL AS c) x",
            )
            .bind(place.org)
            .bind(place.ws)
            .bind(id)
            .bind(place.owner)
            .bind(of)
            .execute(&mut *tx)
            .await?;
        }
        assert!(MarkedCopies.is_copy(&mut tx, place.ws, copy).await?);
        assert!(!MarkedCopies.is_copy(&mut tx, place.ws, source).await?);
        assert!(!MarkedCopies.is_copy(&mut tx, Uuid::new_v4(), copy).await?);
        Ok(())
    }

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
