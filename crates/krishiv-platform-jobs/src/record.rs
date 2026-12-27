// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The audit records of this module, each written in the transaction of the change
//! it tells of.
//!
//! **Decisions of this module** *(mine)*: a call that changes nothing (a `PATCH` that is empty or sends the name the
//! job has, the pause of a paused job, the cancel of a run that is over, a run asked for again under its key) leaves
//! no record. A delete with `cancel_runs=true` leaves a `run.cancel` record of each run it cancels beside its own,
//! tied by the support id. A repair leaves one `run.repair` record. A run the Trigger starts is recorded with the
//! principal it runs as and `actor` `scheduler`; a skipped fire is not recorded, it is a row of the run history. What the
//! platform does to a job or a run by itself (the pause, the cancel of a replaced run) names no principal. A
//! `run_job` task records a `job.run` of the child as the parent run's principal, and a `run.cancel` without a
//! principal when it cancels that child.
//!
//! A refused call's record is the access check's (`krishiv_platform_api::denials`), also for a refusal of a handler here.
//! An allowed call that then fails (a name already taken, a stale `If-Match`, a limit) leaves one `failed` record: the
//! handler makes the change in an [`Attempt`] and ends it with [`By::end`]. A body that is not valid is refused before the
//! transaction and leaves none, as one that does not parse.

use axum::Extension;
use krishiv_platform_api::audited::{Attempt, Changed, Recorder};
use krishiv_platform_api::{Caller, HttpError, RouteEntry};
use krishiv_platform_store::records::audit::{
    AuditRecord, Change, Object, Outcome, Party, PrincipalKind, RecordTable, write_held_record,
    write_record,
};
use krishiv_platform_store::{CrossOrgTx, StoreError, TenantTx};
use krishiv_platform_types::{ApiError, JobId, PlatformId, RunId, TriggerId};
use uuid::Uuid;

use crate::jobs::signed_in;
use crate::model::TriggerKind;
use crate::trigger::TriggerKey;

/// Who asks for a change, with what the change's record takes from the request.
pub(crate) struct By {
    pub(crate) caller: Caller,
    recorder: Recorder,
}

impl By {
    /// The signed-in caller of a request.
    pub(crate) fn of(
        caller: Option<Extension<Caller>>,
        recorder: Recorder,
    ) -> Result<Self, ApiError> {
        signed_in(caller).map(|caller| Self { caller, recorder })
    }

    /// Writes `entry`'s record of a change to the job `id`, which is named `name` now.
    pub(crate) async fn job(
        &self,
        tx: &mut TenantTx,
        entry: &'static RouteEntry,
        (id, name): (Uuid, &str),
        changes: &[Change<'_>],
        details: &[(&str, &str)],
    ) -> Result<(), ApiError> {
        let id = JobId::from_uuid(id).to_string();
        let object = Object {
            kind: "job",
            id: Some(&id),
            name: Some(name),
        };
        self.write(tx, entry, object, changes, details).await
    }

    /// Writes `entry`'s record of a change to the run `id`.
    pub(crate) async fn run(
        &self,
        tx: &mut TenantTx,
        entry: &'static RouteEntry,
        id: Uuid,
        details: &[(&str, &str)],
    ) -> Result<(), ApiError> {
        let id = RunId::from_uuid(id).to_string();
        let object = Object {
            kind: "run",
            id: Some(&id),
            name: None,
        };
        self.write(tx, entry, object, &[], details).await
    }

    /// Ends `attempt` with what the change `made`: commits it, or takes it back and leaves `entry`'s `failed` record on
    /// `object`.
    pub(crate) async fn end<T>(
        &self,
        attempt: Attempt,
        entry: &'static RouteEntry,
        object: Object<'_>,
        made: Result<T, ApiError>,
    ) -> Result<T, ApiError> {
        let on = Changed {
            table: RecordTable::Workspace,
            object,
            changes: &[],
            details: &[],
            compute_id: None,
        };
        attempt
            .end(&self.recorder, entry, &on, made.map_err(HttpError))
            .await
            .map_err(|HttpError(e)| e)
    }

    async fn write(
        &self,
        tx: &mut TenantTx,
        entry: &'static RouteEntry,
        object: Object<'_>,
        changes: &[Change<'_>],
        details: &[(&str, &str)],
    ) -> Result<(), ApiError> {
        let changed = Changed {
            table: RecordTable::Workspace,
            object,
            changes,
            details,
            compute_id: None,
        };
        self.recorder
            .record(tx, entry, &changed)
            .await
            .map_err(|HttpError(e)| e)
    }
}

/// Writes the record of the pause of the job `id`, named `name`, for `why`: its failed runs in a row, or its disabled
/// run-as principal.
pub(crate) async fn auto_paused(
    tx: &mut CrossOrgTx,
    id: Uuid,
    name: &str,
    why: (&str, &str),
) -> Result<(), StoreError> {
    let id = JobId::from_uuid(id).to_string();
    let details = [("actor", "scheduler"), why];
    let mut record = AuditRecord::new(
        Uuid::new_v4(),
        RecordTable::Workspace,
        "job.pause",
        Outcome::Allowed,
    );
    record.object = Some(Object {
        kind: "job",
        id: Some(&id),
        name: Some(name),
    });
    record.details = &details;
    write_held_record(tx, &record).await.map(drop)
}

/// Writes the record of the run `run` that the trigger `key` started of the job named `name`, as `run_as`.
pub(crate) async fn fired(
    tx: &mut CrossOrgTx,
    key: &TriggerKey,
    name: &str,
    run_as: Party<'_, PrincipalKind>,
    run: Uuid,
    kind: TriggerKind,
) -> Result<(), StoreError> {
    let job = JobId::from_uuid(key.job_id).to_string();
    let run = RunId::from_uuid(run).to_string();
    let trigger = TriggerId::from_uuid(key.trigger_id).to_string();
    let details = [
        ("actor", "scheduler"),
        ("run_id", run.as_str()),
        ("trigger", kind.as_str()),
        ("trigger_id", trigger.as_str()),
    ];
    let mut record = AuditRecord::new(
        Uuid::new_v4(),
        RecordTable::Workspace,
        "job.run",
        Outcome::Allowed,
    );
    record.principal = Some(run_as);
    record.object = Some(Object {
        kind: "job",
        id: Some(&job),
        name: Some(name),
    });
    record.details = &details;
    write_held_record(tx, &record).await.map(drop)
}

/// Writes the record of the run `run` that the trigger `key` cancelled because its job's overlap policy replaces runs.
pub(crate) async fn replaced(
    tx: &mut CrossOrgTx,
    key: &TriggerKey,
    run: Uuid,
) -> Result<(), StoreError> {
    let job = JobId::from_uuid(key.job_id).to_string();
    let run_id = RunId::from_uuid(run).to_string();
    let details = [
        ("actor", "scheduler"),
        ("job_id", job.as_str()),
        ("overlap_outcome", "replaced"),
    ];
    let mut record = AuditRecord::new(
        Uuid::new_v4(),
        RecordTable::Workspace,
        "run.cancel",
        Outcome::Allowed,
    );
    record.object = Some(Object {
        kind: "run",
        id: Some(&run_id),
        name: None,
    });
    record.details = &details;
    write_held_record(tx, &record).await.map(drop)
}

/// The audit record of a run that a `run_job` task started, as the principal `by` its own run runs as.
pub(crate) async fn child_run(
    tx: &mut TenantTx,
    job: (Uuid, &str),
    by: Party<'_, PrincipalKind>,
    run: Uuid,
    parent: Uuid,
) -> Result<(), StoreError> {
    let job_id = JobId::from_uuid(job.0).to_string();
    let run = RunId::from_uuid(run).to_string();
    let parent = RunId::from_uuid(parent).to_string();
    let details = [
        ("actor", "run_job"),
        ("parent_run_id", parent.as_str()),
        ("run_id", run.as_str()),
        ("trigger", "manual"),
    ];
    let mut record = AuditRecord::new(
        Uuid::new_v4(),
        RecordTable::Workspace,
        "job.run",
        Outcome::Allowed,
    );
    record.principal = Some(by);
    record.object = Some(Object {
        kind: "job",
        id: Some(&job_id),
        name: Some(job.1),
    });
    record.details = &details;
    write_record(tx, &record).await?;
    Ok(())
}

/// The audit record of a run that was cancelled because the `run_job` task of the run `parent` ended. It names no
/// principal.
pub(crate) async fn child_cancelled(
    tx: &mut TenantTx,
    run: Uuid,
    parent: Uuid,
) -> Result<(), StoreError> {
    let run_id = RunId::from_uuid(run).to_string();
    let parent = RunId::from_uuid(parent).to_string();
    let details = [("parent_run_id", parent.as_str())];
    let mut record = AuditRecord::new(
        Uuid::new_v4(),
        RecordTable::Workspace,
        "run.cancel",
        Outcome::Allowed,
    );
    record.object = Some(Object {
        kind: "run",
        id: Some(&run_id),
        name: None,
    });
    record.details = &details;
    write_record(tx, &record).await?;
    Ok(())
}
