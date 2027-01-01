// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The life of a replication slot that the platform has made for a pipeline.
//!
//! ```text
//! creating -> created -> active <-> idle
//!                 \________\________/ -> lost
//! any of them -> dropping -> (the row is gone)
//!                        \-> orphaned -> (the row is gone)
//! ```
//!
//! The deploy records the slot as `creating`; an update of the pipeline makes it on the source, with a [`Permission`]
//! from here; its report moves the row on. A slot that no one reads keeps the source's log until the disk is full, so
//! the record of one is deleted only when the slot is known to be gone, or when a person says that they handled it.
//!
//! Every step takes the row's lock and is safe to repeat after a crash. A drop is held by its task's id: only the
//! newest task may report how it ended.

use std::time::Duration;

use krishiv_platform_api::audited::{self, Changed};
use krishiv_platform_api::new_support_id;
use krishiv_platform_api::operation::{self, Operation, Outcome, ResourceRef, Scope};
use krishiv_platform_store::TenantTx;
use krishiv_platform_store::outbox::{self, NewEvent};
use krishiv_platform_types::log::Cause;
use krishiv_platform_types::{
    ApiError, CdcSlotId, ConnectionId, ErrorCode, OperationId, PipelineId, PlatformId,
};
use serde_json::{Map, Value, json};
use uuid::Uuid;

pub use super::life_store::LifeRow;
use super::life_store::{self as store, Kept};
use super::tasks::{DropTask, SourceTasks};
use crate::connections::store as connections_store;
use crate::connections::{Connections, db_failed, internal, store_failed};
use crate::context::store::{Author, Tenant};

/// The class of a refusal because of a slot that the platform does not control any more.
pub const SLOT_ORPHANED: &str = "KRISHIV_CDC_SLOT_ORPHANED";
/// The class of the error of a pipeline whose slot was lost.
pub const SLOT_LOST: &str = "KRISHIV_CDC_SLOT_LOST";

/// The class of the refusal of a second pipeline on one source.
pub const SOURCE_ALREADY_READ: &str = "KRISHIV_INGEST_SOURCE_ALREADY_READ";

/// The kind of the operation that drops a slot, and the action of its audit record.
pub const DROP_KIND: &str = "cdc_slot.drop";

/// A drop that has not ended this many seconds after it was asked, or after a worker took it, is taken as lost and
/// asked again.
const DROP_LIMIT: i32 = 300;
/// How long a worker may take for a drop, until its connection is closed. Less than [`DROP_LIMIT`], so that a lost
/// drop is not still at work when the next slot with its name is made.
const DROP_RUNS: Duration = Duration::from_secs(240);
/// The tries of a drop while a reader holds the slot, before a person is told.
const IN_USE_TRIES: i32 = 10;
/// The seconds between those.
const IN_USE_AGAIN: i64 = 30;
/// The seconds to the second try when the server did not answer; each further one waits twice as long.
const UNREACHABLE_AGAIN: i64 = 300;
/// The longest such wait.
const LONGEST_AGAIN: i64 = 6 * 3600;
/// The hours between two notices about the same orphan.
const TOLD_EVERY: i32 = 6;

/// The field of an orphan whose server the record does not know.
const UNKNOWN_SERVER: &str = "system_identifier";

/// A slot that a deploy records. Its maker is the pipeline's next update.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewSlot {
    /// The connection to its source.
    pub connection_id: Uuid,
    /// The pipeline that reads it.
    pub pipeline_id: Uuid,
    /// Its name.
    pub slot_name: String,
    /// The publication it is read with.
    pub publication: String,
    /// Whether the platform makes the publication. It then has the slot's name.
    pub managed_publication: bool,
    /// The server that the plan had, as `host:port`. It is compared and not kept.
    pub server: String,
    /// The database of the source.
    pub database: String,
    /// The tables it is for, as `schema.table`.
    pub tables: Vec<String>,
    /// The log that the source may keep for it, in bytes; none when the source sets no limit.
    pub wal_limit_bytes: Option<i64>,
    /// The server, when a dry run has read it.
    pub system_identifier: Option<String>,
}

/// What an update that starts may do about its slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Permission {
    /// Make the publication and the slot, and fail when something has the name.
    CreateConfirmed,
    /// An earlier update had the permission and did not report: make what is missing, and go on with what is there
    /// if it agrees with the record.
    ResumeCreation,
    /// Read what is there, and make nothing.
    Existing,
}

/// What came of a drop on the source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DropEnd {
    /// Neither the slot nor our publication is there any more.
    Done {
        /// The position that the slot's reader had confirmed, if there was a slot.
        confirmed_lsn: Option<String>,
    },
    /// A reader holds the slot.
    InUse,
    /// What has the name is not what was recorded: this field is different. It was left alone.
    Differs(String),
    /// The server did not answer, or refused the login, or the task was lost.
    Unreachable,
}

/// What [`begin_drop`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dropping {
    /// Nothing was ever made on the source, so the record is gone.
    Forgotten,
    /// The drop is due.
    Due,
    /// Whether the slot is ours cannot be known: a person decides.
    Orphaned,
}

fn conflict(class: &str, message: String, facts: Map<String, Value>) -> ApiError {
    ApiError::new(ErrorCode::Conflict, message)
        .with_class(class, None)
        .with_facts(facts)
}

/// The refusal of a deploy or a start because of `row`.
fn orphaned(row: &LifeRow) -> ApiError {
    let cause = row.orphan_cause.as_deref().unwrap_or("unreachable");
    let mut facts = Map::new();
    facts.insert(
        "slot_id".into(),
        json!(CdcSlotId::from_uuid(row.id).to_string()),
    );
    facts.insert("slot_name".into(), json!(row.slot_name));
    facts.insert("cause".into(), json!(cause));
    if let Some(field) = &row.orphan_field {
        facts.insert("field".into(), json!(field));
    }
    let message = format!(
        "The replication slot {} of an earlier stream is still to be dropped on the source.",
        row.slot_name
    );
    conflict(SLOT_ORPHANED, message, facts).with_hint(
        "Wait until it is dropped, or look at it on the page of the replication slots, then try again.",
    )
}

fn gone(what: &'static str) -> ApiError {
    internal(Cause::new(what).words(": the slot has no record"))
}

async fn locked(
    tx: &mut TenantTx,
    at: Tenant,
    id: Uuid,
    what: &'static str,
) -> Result<LifeRow, ApiError> {
    store::lock(tx, at, id)
        .await
        .map_err(db_failed)?
        .ok_or_else(|| gone(what))
}

/// The port of a connection that names none.
const DEFAULT_PORT: u64 = 5432;

/// What is known of a source before a slot is made on it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceFacts {
    /// The server of the connection, as `host:port`.
    pub server: String,
    /// The database of the connection.
    pub database: String,
    /// The log that the source may keep for a slot, when a reading of one on this connection said so.
    pub wal_limit_bytes: Option<i64>,
    /// Another pipeline that has a slot there.
    pub read_by: Option<Uuid>,
}

/// The server that `options` of a connection to a database name, as `host:port`.
fn server_in(options: &Map<String, Value>) -> String {
    let host = options
        .get("host")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let port = options
        .get("port")
        .and_then(Value::as_u64)
        .unwrap_or(DEFAULT_PORT);
    format!("{host}:{port}")
}

/// The server of `connection_id`, as `host:port`; none when there is no such connection. It stays the same while a
/// pipeline has a slot there.
///
/// # Errors
/// `500` when the database fails.
pub async fn server_of(
    tx: &mut TenantTx,
    at: Tenant,
    connection_id: Uuid,
) -> Result<Option<String>, ApiError> {
    let connection = connections_store::get(tx, at, connection_id)
        .await
        .map_err(db_failed)?;
    Ok(connection.map(|connection| server_in(&connection.options)))
}

/// What is known of the source behind `connection_id`, for the pipeline `pipeline_id`.
///
/// # Errors
/// `404` when there is no such connection, `400` when it is not one to a database whose changes can be read.
pub async fn source_facts(
    tx: &mut TenantTx,
    at: Tenant,
    connection_id: Uuid,
    pipeline_id: Uuid,
) -> Result<SourceFacts, ApiError> {
    let connection = connections_store::get(tx, at, connection_id)
        .await
        .map_err(db_failed)?
        .ok_or_else(ApiError::not_found)?;
    let database = connection.options.get("database").and_then(Value::as_str);
    let (Some(database), "postgres") = (database, connection.kind.as_str()) else {
        return Err(ApiError::new(
            ErrorCode::InvalidRequest,
            format!(
                "`{}` is not a connection to a PostgreSQL database, so no changes can be read through it.",
                connection.name
            ),
        ));
    };
    Ok(SourceFacts {
        server: server_in(&connection.options),
        database: database.to_owned(),
        wal_limit_bytes: store::newest_bound(tx, at, connection_id)
            .await
            .map_err(db_failed)?,
        read_by: store::other_reader(tx, at, connection_id, pipeline_id)
            .await
            .map_err(db_failed)?,
    })
}

/// The refusal of a second pipeline on a source that `reader` reads.
fn already_read(reader: Uuid) -> ApiError {
    let reader = PipelineId::from_uuid(reader).to_string();
    let message = format!("The pipeline {reader} already reads the changes of this source.");
    let facts = Map::from_iter([("pipeline_id".to_owned(), json!(reader))]);
    conflict(SOURCE_ALREADY_READ, message, facts)
        .with_hint("Add the tables to that pipeline: one slot on a source serves them all.")
}

/// Whether `row` is the record of the objects that `new` asks for.
fn is_of(row: &LifeRow, new: &NewSlot) -> bool {
    row.publication.as_deref() == Some(new.publication.as_str())
        && (row.publication_mode.as_deref() == Some("managed")) == new.managed_publication
        && row.database_name.as_deref() == Some(new.database.as_str())
}

/// Records the slot that a deploy makes, or takes the new list of tables of the one it has. Answers its id.
///
/// # Errors
/// `409` [`SLOT_ORPHANED`] while the name belongs to an older slot, whose drop is then due at once; `409` when another
/// pipeline or a watched slot has the name, or another pipeline reads the source ([`SOURCE_ALREADY_READ`]).
pub async fn reserve(tx: &mut TenantTx, by: Author, new: &NewSlot) -> Result<Uuid, ApiError> {
    let at = Tenant {
        org_id: by.org_id,
        workspace_id: by.workspace_id,
    };
    let tables = serde_json::to_string(&new.tables)
        .map_err(|_| internal("the tables of a slot are not JSON".into()))?;
    store::lock_source(tx, new.connection_id)
        .await
        .map_err(db_failed)?;
    let mut found = store::lock_named(tx, at, new.connection_id, &new.slot_name)
        .await
        .map_err(db_failed)?;
    // A deploy that came to nothing left the record of a slot that nothing made, perhaps with another publication.
    if let Some(row) = found.as_ref()
        && row.pipeline_id == Some(new.pipeline_id)
        && row.origin == "managed"
        && row.state == "creating"
        && !row.begun()
        && !is_of(row, new)
    {
        store::delete(tx, at, row.id).await.map_err(db_failed)?;
        found = None;
    }
    let Some(row) = found else {
        let reader = store::other_reader(tx, at, new.connection_id, new.pipeline_id)
            .await
            .map_err(db_failed)?;
        if let Some(reader) = reader {
            return Err(already_read(reader));
        }
        let id = store::insert(tx, by, new, &tables)
            .await
            .map_err(db_failed)?;
        // The new row keeps the connection's address as it is from here on, and it may have changed just before.
        let now = connections_store::get(tx, at, new.connection_id)
            .await
            .map_err(db_failed)?
            .ok_or_else(ApiError::not_found)?;
        if now.options.get("database").and_then(Value::as_str) != Some(new.database.as_str())
            || server_in(&now.options) != new.server
        {
            return Err(ApiError::new(
                ErrorCode::Conflict,
                "The connection was changed to another server or database in the meantime.",
            )
            .with_hint("Look at the plan again, and deploy it."));
        }
        return Ok(id);
    };
    if row.origin != "managed" || row.pipeline_id != Some(new.pipeline_id) {
        return Err(ApiError::new(
            ErrorCode::Conflict,
            "Another replication slot with this name is recorded on the connection.",
        ));
    }
    if matches!(row.state.as_str(), "dropping" | "orphaned") {
        return Err(orphaned(&row));
    }
    store::set_tables(tx, at, row.id, &tables, new.wal_limit_bytes)
        .await
        .map_err(db_failed)?;
    Ok(row.id)
}

/// What an update that starts now may do. The caller commits this before the update can reach the source, so a crash
/// in between leaves a record that says the objects may be there.
///
/// # Errors
/// `409` when the slot was lost, or is being dropped.
pub async fn starting(tx: &mut TenantTx, at: Tenant, id: Uuid) -> Result<Permission, ApiError> {
    let row = locked(tx, at, id, "an update starts").await?;
    match row.state.as_str() {
        "creating" => {
            // An earlier update had the permission and did not report: what is there may be its work.
            let unreported = row.started && (!row.refused || row.tried_again);
            store::creation_started(tx, at, id, unreported)
                .await
                .map_err(db_failed)?;
            Ok(if row.started && !row.refused {
                Permission::ResumeCreation
            } else {
                // Also after a refusal: it makes the objects only when both are gone, and fails again otherwise.
                Permission::CreateConfirmed
            })
        }
        "lost" => {
            let mut facts = Map::new();
            facts.insert("slot_name".into(), json!(row.slot_name));
            let message = format!(
                "The source dropped the log that the replication slot {} needs, so changes are missing.",
                row.slot_name
            );
            Err(conflict(SLOT_LOST, message, facts).with_hint("Sync its tables again."))
        }
        "dropping" | "orphaned" => Err(orphaned(&row)),
        _ => Ok(Permission::Existing),
    }
}

/// An update reports that the slot is there, on this server. Records it once, also when the slot is on its way out:
/// its drop needs to know the server.
///
/// # Errors
/// The store failed.
pub async fn made(
    tx: &mut TenantTx,
    at: Tenant,
    id: Uuid,
    by: Uuid,
    system_identifier: &str,
    resumed: bool,
) -> Result<(), ApiError> {
    let row = locked(tx, at, id, "a slot was made").await?;
    match row.state.as_str() {
        "creating" => store::created(tx, at, id, system_identifier).await,
        "dropping" | "orphaned" if row.system_identifier.is_none() => {
            let due = row.state == "orphaned"
                && row.drop_task_id.is_none()
                && row.orphan_field.as_deref() == Some(UNKNOWN_SERVER);
            store::identified(tx, at, id, system_identifier, due).await
        }
        _ => return Ok(()),
    }
    .map_err(db_failed)?;
    let shown = CdcSlotId::from_uuid(id).to_string();
    let connection = ConnectionId::from_uuid(row.connection_id).to_string();
    let on = Changed {
        details: &[
            ("connection_id", connection.as_str()),
            (
                "publication",
                row.publication.as_deref().unwrap_or_default(),
            ),
            ("resumed", if resumed { "true" } else { "false" }),
        ],
        ..super::routes::slot_changed(&shown, &row.slot_name)
    };
    audited::record_for(tx, by, "cdc_slot.create", &on).await
}

/// An update reports that something had the name, so it made nothing. Nothing of it is ever taken as ours.
///
/// # Errors
/// The store failed.
pub async fn creation_refused(tx: &mut TenantTx, at: Tenant, id: Uuid) -> Result<(), ApiError> {
    let row = locked(tx, at, id, "a creation was refused").await?;
    if row.state != "creating" {
        return Ok(());
    }
    store::creation_refused(tx, at, id).await.map_err(db_failed)
}

/// Whether the slot's pipeline should be reading it from now on. A slot that is lost or being dropped stays so.
///
/// # Errors
/// The store failed.
pub async fn reading(
    tx: &mut TenantTx,
    at: Tenant,
    id: Uuid,
    running: bool,
) -> Result<(), ApiError> {
    let row = locked(tx, at, id, "a pipeline started or stopped").await?;
    let next = if running { "active" } else { "idle" };
    if !matches!(row.state.as_str(), "created" | "active" | "idle") || row.state == next {
        return Ok(());
    }
    store::set_state(tx, at, id, next).await.map_err(db_failed)
}

/// The slots that the platform made for a pipeline, locked.
///
/// # Errors
/// The store failed.
pub async fn of_pipeline(
    tx: &mut TenantTx,
    at: Tenant,
    pipeline_id: Uuid,
) -> Result<Vec<LifeRow>, ApiError> {
    store::of_pipeline(tx, at, pipeline_id)
        .await
        .map_err(db_failed)
}

/// Confirms the drop of a slot for `by`, in the transaction of what makes it superfluous. [`Connections::sweep_drops`]
/// does the rest, also after a crash.
///
/// # Errors
/// The store failed.
pub async fn begin_drop(
    tx: &mut TenantTx,
    at: Tenant,
    id: Uuid,
    by: Uuid,
) -> Result<Dropping, ApiError> {
    let Some(row) = store::lock(tx, at, id).await.map_err(db_failed)? else {
        return Ok(Dropping::Forgotten);
    };
    if row.state == "creating" {
        if !row.begun() {
            store::delete(tx, at, id).await.map_err(db_failed)?;
            return Ok(Dropping::Forgotten);
        }
        if row.refused {
            orphan(tx, at, &row, "not_ours", None, None).await?;
            return Ok(Dropping::Orphaned);
        }
    }
    if row.orphan_cause.as_deref() == Some("not_ours") {
        return Ok(Dropping::Orphaned);
    }
    if row.drop_task_id.is_none() {
        store::dropping(tx, at, id, by).await.map_err(db_failed)?;
    }
    Ok(Dropping::Due)
}

/// Keeps the row as an orphan, and tells its people when they were not told lately.
async fn orphan(
    tx: &mut TenantTx,
    at: Tenant,
    row: &LifeRow,
    cause: &str,
    field: Option<&str>,
    again_in: Option<i64>,
) -> Result<(), ApiError> {
    let tell = store::is_untold(tx, at, row.id, TOLD_EVERY)
        .await
        .map_err(db_failed)?;
    let kept = Kept {
        state: "orphaned",
        cause: Some(cause),
        field,
        again_in,
        tell,
    };
    let version = store::drop_failed(tx, at, row.id, kept)
        .await
        .map_err(db_failed)?;
    if tell {
        tell_orphaned(tx, at, row, version, cause).await?;
    }
    Ok(())
}

async fn tell_orphaned(
    tx: &mut TenantTx,
    at: Tenant,
    row: &LifeRow,
    version: i64,
    cause: &str,
) -> Result<(), ApiError> {
    let data = json!({
        "slot_id": row.id, "connection_id": row.connection_id, "pipeline_id": row.pipeline_id,
        "cause": cause, "confirmed_lsn": row.confirmed_lsn,
    });
    emit(tx, at, row.id, version, "cdc_slot.orphaned", &data).await
}

/// Writes an event of a slot. Its data has ids, positions and counts only. `version` is the row's after the change.
pub(super) async fn emit(
    tx: &mut TenantTx,
    at: Tenant,
    slot_id: Uuid,
    version: i64,
    kind: &str,
    data: &Value,
) -> Result<(), ApiError> {
    outbox::append(
        tx,
        &NewEvent {
            id: Uuid::new_v4(),
            kind: kind.to_owned(),
            workspace_id: Some(at.workspace_id),
            subject_type: "cdc_slot".to_owned(),
            subject_id: slot_id,
            seq: version,
            actor: json!({ "system": "cdc-slots" }).to_string(),
            data: data.to_string(),
            schema: 1,
        },
    )
    .await
    .map(drop)
    .map_err(store_failed)
}

/// Asks for the drop of `row`, which the caller has locked, and shows it as an operation. `None` when the record does
/// not say enough to be sure which slot it is.
pub(super) async fn ask_drop(
    tx: &mut TenantTx,
    tasks: &dyn SourceTasks,
    at: Tenant,
    row: &LifeRow,
    by: Uuid,
) -> Result<Option<Operation>, ApiError> {
    let (Some(system_identifier), Some(database)) = (&row.system_identifier, &row.database_name)
    else {
        return Ok(None);
    };
    let connection = connections_store::get(tx, at, row.connection_id)
        .await
        .map_err(db_failed)?
        .ok_or_else(|| gone("a drop was due on a connection that is gone"))?;
    let scope = Scope::Workspace(at.workspace_id);
    let target = ResourceRef::of(CdcSlotId::from_uuid(row.id));
    let operation = operation::create(tx, at.org_id, scope, DROP_KIND, target, by).await?;
    let task = DropTask {
        task_id: operation.id.as_uuid(),
        slot_id: row.id,
        connection_id: row.connection_id,
        connection_version: connection.version,
        slot_name: row.slot_name.clone(),
        system_identifier: system_identifier.clone(),
        database: database.clone(),
        publication: row.publication_mode.as_deref() == Some("managed"),
        by,
    };
    store::drop_asked(tx, at, row.id, task.task_id, by)
        .await
        .map_err(db_failed)?;
    tasks.drop_slot(tx, at, &task).await.map_err(store_failed)?;
    Ok(Some(operation))
}

fn failure(end: &DropEnd) -> Value {
    let (code, class, message) = match end {
        DropEnd::Done { .. } | DropEnd::InUse => (
            ErrorCode::NotReady,
            "KRISHIV_CDC_SLOT_IN_USE",
            "A reader holds the replication slot.".to_owned(),
        ),
        DropEnd::Differs(field) => (
            ErrorCode::Conflict,
            SLOT_ORPHANED,
            format!(
                "What has this name on the source is not what was recorded: its {field} differs. \
                 It was left alone."
            ),
        ),
        DropEnd::Unreachable => (
            ErrorCode::Unavailable,
            SLOT_ORPHANED,
            "The source did not take the drop of the replication slot.".to_owned(),
        ),
    };
    json!({
        "code": code, "class": class, "message": message, "support_id": new_support_id().to_string(),
    })
}

/// Ends the operation of a drop. One that a person or another try has ended already stays as it is.
async fn end_operation(
    tx: &mut TenantTx,
    at: Tenant,
    task_id: Uuid,
    outcome: &Outcome,
    slot_name: &str,
) -> Result<(), ApiError> {
    let scope = Scope::Workspace(at.workspace_id);
    match operation::finish(tx, scope, OperationId::from_uuid(task_id), outcome).await {
        Ok(ended) => {
            audited::record_operation_end(tx, scope, &ended, outcome, Some(slot_name)).await
        }
        Err(error) if matches!(error.code(), ErrorCode::Conflict | ErrorCode::NotFound) => Ok(()),
        Err(error) => Err(error),
    }
}

/// Hands the drop `task_id` to a worker, which must call this before it touches the source, and commit it. Answers how
/// long the worker may take until its connection is closed. `None` when that task no longer holds the drop, or was
/// handed out before: the worker then leaves the source alone. Two workers with one task could otherwise run one after
/// the other, and the later one drop the pipeline's next slot. For a worker that died the sweep asks again, as another
/// task.
///
/// The limit counts from here and not from when the drop was asked, since a task may wait for a worker for long. So
/// the sweep never asks for a second drop, and no next slot with this name is made, while this one may be at work.
///
/// # Errors
/// The store failed.
pub async fn hand_out_drop(
    tx: &mut TenantTx,
    at: Tenant,
    slot_id: Uuid,
    task_id: Uuid,
) -> Result<Option<Duration>, ApiError> {
    let taken = store::drop_handed_out(tx, at, slot_id, task_id)
        .await
        .map_err(db_failed)?;
    Ok(taken.then_some(DROP_RUNS))
}

/// Takes the report of the drop `task_id`. `false` when that task no longer holds the drop, and then nothing changes.
///
/// # Errors
/// The store failed.
pub async fn end_drop(
    tx: &mut TenantTx,
    at: Tenant,
    slot_id: Uuid,
    task_id: Uuid,
    end: &DropEnd,
) -> Result<bool, ApiError> {
    let row = store::lock(tx, at, slot_id).await.map_err(db_failed)?;
    let Some(row) = row.filter(|row| row.drop_task_id == Some(task_id)) else {
        return Ok(false);
    };
    let outcome = match end {
        DropEnd::Done { .. } => Outcome::Succeeded(None),
        other => Outcome::Failed(failure(other)),
    };
    end_operation(tx, at, task_id, &outcome, &row.slot_name).await?;
    match end {
        DropEnd::Done { .. } => store::delete(tx, at, slot_id).await.map_err(db_failed)?,
        DropEnd::InUse if row.state == "dropping" && row.drop_attempts < IN_USE_TRIES => {
            let kept = Kept {
                state: "dropping",
                cause: None,
                field: None,
                again_in: Some(IN_USE_AGAIN),
                tell: false,
            };
            store::drop_failed(tx, at, slot_id, kept)
                .await
                .map_err(db_failed)?;
        }
        DropEnd::InUse => {
            orphan(
                tx,
                at,
                &row,
                "in_use",
                None,
                Some(unreachable_again(row.drop_attempts)),
            )
            .await?;
        }
        DropEnd::Differs(field) => {
            orphan(tx, at, &row, "check_refused", Some(field), None).await?;
        }
        DropEnd::Unreachable => {
            let again = unreachable_again(row.drop_attempts);
            orphan(tx, at, &row, "unreachable", None, Some(again)).await?;
        }
    }
    Ok(true)
}

/// Deletes the record of `row`, which the caller has locked, because a person dropped the slot. The operation of a drop
/// that no worker has taken ends: the worker finds no record and does nothing.
///
/// # Errors
/// `409` while a worker may be at work on the source. Without the record the pipeline could make its next slot, which
/// has the same name, and that work would drop it.
pub(super) async fn forget(tx: &mut TenantTx, at: Tenant, row: &LifeRow) -> Result<(), ApiError> {
    if row.drop_task_id.is_some() && row.drop_handed_out {
        return Err(
            ApiError::new(ErrorCode::Conflict, "A drop of this slot is running.")
                .with_hint("It ends within five minutes. Then look at the slot again."),
        );
    }
    if let Some(task) = row.drop_task_id {
        let outcome = Outcome::Failed(failure(&DropEnd::Unreachable));
        end_operation(tx, at, task, &outcome, &row.slot_name).await?;
    }
    store::delete(tx, at, row.id).await.map_err(db_failed)
}

/// The seconds until the next try after `failed` ones.
fn unreachable_again(failed: i32) -> i64 {
    let doublings = u32::try_from(failed).unwrap_or(0).min(16);
    (UNREACHABLE_AGAIN << doublings).min(LONGEST_AGAIN)
}

/// What a pass of [`Connections::sweep_drops`] did.
#[derive(Debug, Default)]
pub struct Swept {
    /// The slots it took a step for.
    pub done: usize,
    /// Why the others stay for the next pass.
    pub failed: Vec<ApiError>,
}

impl Connections {
    /// Asks for every drop that is due, and again for each whose task was lost, and tells again of each orphan that is
    /// still there. A loop of `platformd` calls it.
    ///
    /// # Errors
    /// The store failed before any slot was looked at. What fails for one slot is in the answer.
    pub async fn sweep_drops(&self) -> Result<Swept, ApiError> {
        let mut tx = self
            .store()
            .cross_organization()
            .await
            .map_err(store_failed)?;
        let due = store::drops_due(&mut tx, DROP_LIMIT)
            .await
            .map_err(db_failed)?;
        let untold = store::untold(&mut tx, TOLD_EVERY)
            .await
            .map_err(db_failed)?;
        tx.rollback().await.map_err(store_failed)?;
        let mut swept = Swept::default();
        for place in due {
            match self.sweep_drop(place.tenant(), place.id).await {
                Ok(()) => swept.done += 1,
                Err(error) => swept.failed.push(error),
            }
        }
        // After the drops: the step of one may have told already.
        for place in untold {
            match self.tell_again(place.tenant(), place.id).await {
                Ok(true) => swept.done += 1,
                Ok(false) => {}
                Err(error) => swept.failed.push(error),
            }
        }
        Ok(swept)
    }

    /// Tells of an orphan, unless somebody was told since or it is gone.
    async fn tell_again(&self, at: Tenant, id: Uuid) -> Result<bool, ApiError> {
        let mut tx = self
            .store()
            .workspace(at.org_id, at.workspace_id)
            .await
            .map_err(store_failed)?;
        let row = store::lock(&mut tx, at, id).await.map_err(db_failed)?;
        let Some(row) = row.filter(|row| row.state == "orphaned") else {
            return Ok(false);
        };
        if !store::is_untold(&mut tx, at, id, TOLD_EVERY)
            .await
            .map_err(db_failed)?
        {
            return Ok(false);
        }
        let version = store::told(&mut tx, at, id).await.map_err(db_failed)?;
        let cause = row.orphan_cause.as_deref().unwrap_or("unreachable");
        tell_orphaned(&mut tx, at, &row, version, cause).await?;
        tx.commit().await.map_err(store_failed)?;
        Ok(true)
    }

    async fn sweep_drop(&self, at: Tenant, id: Uuid) -> Result<(), ApiError> {
        let mut tx = self
            .store()
            .workspace(at.org_id, at.workspace_id)
            .await
            .map_err(store_failed)?;
        let Some(row) = store::lock(&mut tx, at, id).await.map_err(db_failed)? else {
            return Ok(());
        };
        // Another pass may have taken it since.
        if !store::is_due(&mut tx, at, id, DROP_LIMIT)
            .await
            .map_err(db_failed)?
        {
            return Ok(());
        }
        if let Some(lost) = row.drop_task_id {
            let outcome = Outcome::Failed(failure(&DropEnd::Unreachable));
            end_operation(&mut tx, at, lost, &outcome, &row.slot_name).await?;
        }
        let by = row.drop_confirmed_by.unwrap_or(row.created_by);
        if !self.tasks().ready() {
            let again = unreachable_again(row.drop_attempts);
            orphan(&mut tx, at, &row, "unreachable", None, Some(again)).await?;
        } else if ask_drop(&mut tx, self.tasks(), at, &row, by)
            .await?
            .is_none()
        {
            let field = Some(UNKNOWN_SERVER);
            orphan(&mut tx, at, &row, "check_refused", field, None).await?;
        }
        tx.commit().await.map_err(store_failed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_wait_for_a_server_that_does_not_answer_doubles_up_to_six_hours() {
        assert_eq!(unreachable_again(0), 300);
        assert_eq!(unreachable_again(1), 600);
        assert_eq!(unreachable_again(6), 19_200);
        assert_eq!(unreachable_again(7), LONGEST_AGAIN);
        assert_eq!(unreachable_again(i32::MAX), LONGEST_AGAIN);
    }

    #[test]
    fn a_failed_drop_names_the_field_that_differs() {
        let error = failure(&DropEnd::Differs("system_identifier".into()));
        assert_eq!(error["class"], SLOT_ORPHANED);
        assert!(
            error["message"]
                .as_str()
                .is_some_and(|m| m.contains("system_identifier"))
        );
    }
}
