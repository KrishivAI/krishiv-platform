// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The streams of a pipeline: one record for each table whose changes it reads, and how that record follows the
//! deployed files, a pause and a deletion.
//!
//! The record is a mirror for people. Where a stream goes on reading is in the commits of its target table, and nothing
//! here decides it. Every change of a state is written with its event in the transaction that makes it, under the lock
//! of the pipeline's row. A removed stream is never revived: a table that comes back is a new stream.

use std::collections::BTreeSet;

use krishiv_platform_store::TenantTx;
use krishiv_platform_store::outbox::{self, NewEvent};
use krishiv_platform_types::{ApiError, IngestStreamId, PipelineId, PlatformId as _};
use serde_json::json;
use sqlx::Row as _;
use sqlx::postgres::PgRow;
use uuid::Uuid;

use crate::checks::{internal, sql_error};
use crate::plan::Planned;
use crate::runs::live_plan;
use crate::seams::Subject;
use crate::slot_plan::{ReadTable, SLOT_LOST, reads_of};
use crate::slot_seams::StreamError;

pub(crate) const PENDING: &str = "pending";
pub(crate) const SNAPSHOTTING: &str = "snapshotting";
pub(crate) const STREAMING: &str = "streaming";
pub(crate) const DEGRADED: &str = "degraded";
pub(crate) const PAUSED: &str = "paused";
pub(crate) const FAILED: &str = "failed";
pub(crate) const RESYNC_PENDING: &str = "resync_pending";
pub(crate) const RESYNCING: &str = "resyncing";
pub(crate) const REMOVED: &str = "removed";

/// What a stream's record says that decides what happens to it next.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Stream {
    pub(crate) id: Uuid,
    pub(crate) connection: Uuid,
    pub(crate) object: String,
    pub(crate) target: String,
    pub(crate) mode: String,
    pub(crate) state: String,
    pub(crate) error_class: Option<String>,
    pub(crate) excluded: bool,
    pub(crate) detached: bool,
    pub(crate) unpublished: bool,
    /// Whether a run took in something of it.
    pub(crate) progressed: bool,
}

const COLUMNS: &str = "SELECT id, connection_id, source_object, target_table, mode, state, last_error_class, excluded, \
     detached_at IS NOT NULL AS detached, unpublished_at IS NOT NULL AS unpublished, \
     (state IN ('snapshotting', 'streaming', 'degraded') OR position_display IS NOT NULL \
     OR position_commit IS NOT NULL OR rows_copied > 0) AS progressed FROM ingest_streams";

impl Stream {
    fn of(row: &PgRow) -> Result<Self, sqlx::Error> {
        Ok(Self {
            id: row.try_get("id")?,
            connection: row.try_get("connection_id")?,
            object: row.try_get("source_object")?,
            target: row.try_get("target_table")?,
            mode: row.try_get("mode")?,
            state: row.try_get("state")?,
            error_class: row.try_get("last_error_class")?,
            excluded: row.try_get("excluded")?,
            detached: row.try_get("detached")?,
            unpublished: row.try_get("unpublished")?,
            progressed: row.try_get("progressed")?,
        })
    }

    /// Whether `table` of `connection` is what it reads.
    fn reads(&self, connection: Uuid, table: &ReadTable) -> bool {
        self.connection == connection && self.object == table.object && self.target == table.target
    }
}

/// Every stream of the pipeline that a run or a deploy still has to do with, locked: the live ones, those whose end the
/// engine has not reported, and those that a person detached from files that still name them.
pub(crate) async fn current(tx: &mut TenantTx, subject: &Subject) -> Result<Vec<Stream>, ApiError> {
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "{COLUMNS} WHERE owner_id = $1 AND (state <> 'removed' OR excluded OR detached_at IS NULL \
         OR unpublished_at IS NULL) ORDER BY source_object, id FOR UPDATE"
    )))
    .bind(subject.pipeline_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(sql_error)?
    .iter()
    .map(Stream::of)
    .collect::<Result<_, _>>()
    .map_err(sql_error)
}

/// The stream `id` of the pipeline, locked.
pub(crate) async fn one(
    tx: &mut TenantTx,
    subject: &Subject,
    id: Uuid,
) -> Result<Option<Stream>, ApiError> {
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "{COLUMNS} WHERE owner_id = $1 AND id = $2 FOR UPDATE"
    )))
    .bind(subject.pipeline_id)
    .bind(id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(sql_error)?
    .as_ref()
    .map(Stream::of)
    .transpose()
    .map_err(sql_error)
}

/// Who or what changes a stream.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Cause {
    /// The person or service principal; none when the platform or the engine did it.
    pub(crate) by: Option<Uuid>,
    /// The run it happened in.
    pub(crate) run: Option<Uuid>,
}

impl Cause {
    pub(crate) const fn person(by: Uuid) -> Self {
        Self {
            by: Some(by),
            run: None,
        }
    }

    pub(crate) const fn run(run: Uuid) -> Self {
        Self {
            by: None,
            run: Some(run),
        }
    }
}

/// An error that the platform found, and not the source.
pub(crate) fn found(class: &str) -> StreamError {
    StreamError {
        class: class.to_owned(),
        ..StreamError::default()
    }
}

/// Writes a line of the stream's history. The caller holds its row.
pub(crate) async fn note(
    tx: &mut TenantTx,
    subject: &Subject,
    stream: Uuid,
    kind: &str,
    (before, after): (Option<&str>, Option<&str>),
    cause: Cause,
) -> Result<(), ApiError> {
    sqlx::query(
        "WITH s AS (UPDATE ingest_streams SET last_seq = last_seq + 1 WHERE id = $3 RETURNING last_seq) \
         INSERT INTO ingest_events (org_id, workspace_id, stream_id, seq, kind, before, after, actor, update_id) \
         SELECT $1, $2, $3, s.last_seq, $4, $5, $6, $7, $8 FROM s",
    )
    .bind(subject.org_id)
    .bind(subject.workspace_id)
    .bind(stream)
    .bind(kind)
    .bind(before)
    .bind(after)
    .bind(cause.by)
    .bind(cause.run)
    .execute(&mut **tx)
    .await
    .map(drop)
    .map_err(sql_error)
}

/// Tells everyone who may read the pipeline that a stream is in another state.
async fn tell(
    tx: &mut TenantTx,
    subject: &Subject,
    (stream, version): (Uuid, i64),
    (state, class): (&str, Option<&str>),
    cause: Cause,
) -> Result<(), ApiError> {
    let actor = cause.by.map_or_else(
        || json!({ "system": "pipelines" }),
        |by| json!({ "principal_id": by }),
    );
    let data = json!({
        "stream_id": IngestStreamId::from_uuid(stream).to_string(),
        "owner_kind": "pipeline",
        "owner_id": PipelineId::from_uuid(subject.pipeline_id).to_string(),
        "state": state,
        "last_error_class": class,
    });
    outbox::append(
        tx,
        &NewEvent {
            id: Uuid::new_v4(),
            kind: "stream.state".to_owned(),
            workspace_id: Some(subject.workspace_id),
            subject_type: "ingest_stream".to_owned(),
            subject_id: stream,
            seq: version,
            actor: actor.to_string(),
            data: data.to_string(),
            schema: 1,
        },
    )
    .await
    .map(drop)
    .map_err(krishiv_platform_api::store_error)
}

/// Brings `stream` into `state`, with `error` as its error and without one where that is none. Changes nothing when it
/// is there already with the same error.
pub(crate) async fn bring(
    tx: &mut TenantTx,
    subject: &Subject,
    stream: &Stream,
    state: &str,
    error: Option<&StreamError>,
    cause: Cause,
) -> Result<(), ApiError> {
    let class = error.map(|e| e.class.as_str());
    if stream.state == state && stream.error_class.as_deref() == class {
        return Ok(());
    }
    let version: i64 = sqlx::query_scalar(
        "UPDATE ingest_streams SET state = $2, last_error_class = $3, last_error_sqlstate = $4, \
         last_error_constraint = $5, last_error_table = $6, version = version + 1, updated_at = now() \
         WHERE id = $1 RETURNING version",
    )
    .bind(stream.id)
    .bind(state)
    .bind(class)
    .bind(error.and_then(|e| e.sqlstate.as_deref()))
    .bind(error.and_then(|e| e.constraint.as_deref()))
    .bind(error.and_then(|e| e.table.as_deref()))
    .fetch_one(&mut **tx)
    .await
    .map_err(sql_error)?;
    let change = (Some(stream.state.as_str()), Some(state));
    note(tx, subject, stream.id, "state", change, cause).await?;
    tell(tx, subject, (stream.id, version), (state, class), cause).await
}

/// Makes the record of a table that is read from now on.
async fn add(
    tx: &mut TenantTx,
    subject: &Subject,
    (connection, table): (Uuid, &ReadTable),
    (state, class): (&str, Option<&str>),
    cause: Cause,
) -> Result<(), ApiError> {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO ingest_streams (org_id, workspace_id, id, owner_kind, owner_id, connection_id, source_object, \
         target_table, target_table_id, mode, state, last_error_class) \
         VALUES ($1, $2, $3, 'pipeline', $4, $5, $6, $7, (SELECT d.table_id FROM pipeline_datasets d \
         WHERE d.pipeline_id = $4 AND d.name = $7 AND d.retired_at IS NULL LIMIT 1), $8, $9, $10)",
    )
    .bind(subject.org_id)
    .bind(subject.workspace_id)
    .bind(id)
    .bind(subject.pipeline_id)
    .bind(connection)
    .bind(&table.object)
    .bind(&table.target)
    .bind(&table.mode)
    .bind(state)
    .bind(class)
    .execute(&mut **tx)
    .await
    .map_err(sql_error)?;
    note(tx, subject, id, "created", (None, Some(state)), cause).await?;
    tell(tx, subject, (id, 1), (state, class), cause).await
}

/// Ends the request to sync `stream` again that is open, as `state`.
pub(crate) async fn end_requests(
    tx: &mut TenantTx,
    stream: Uuid,
    state: &str,
    class: Option<&str>,
) -> Result<(), ApiError> {
    sqlx::query(
        "UPDATE resync_requests SET state = $2, last_error_class = $3, version = version + 1, updated_at = now() \
         WHERE stream_id = $1 AND state IN ('confirmed', 'running')",
    )
    .bind(stream)
    .bind(state)
    .bind(class)
    .execute(&mut **tx)
    .await
    .map(drop)
    .map_err(sql_error)
}

/// Fails `stream`, and with it the request to sync it again that is open.
pub(crate) async fn fail(
    tx: &mut TenantTx,
    subject: &Subject,
    stream: &Stream,
    error: &StreamError,
    cause: Cause,
) -> Result<(), ApiError> {
    end_requests(tx, stream.id, FAILED, Some(&error.class)).await?;
    bring(tx, subject, stream, FAILED, Some(error), cause).await
}

/// Ends the record of `stream`. The engine still takes it out of the slot's record and the publication.
pub(crate) async fn remove(
    tx: &mut TenantTx,
    subject: &Subject,
    stream: &Stream,
    cause: Cause,
) -> Result<(), ApiError> {
    end_requests(tx, stream.id, "cancelled", None).await?;
    bring(tx, subject, stream, REMOVED, None, cause).await
}

/// Ends the wait for the engine to take removed streams out of a slot that is itself dropped.
pub(crate) async fn slot_gone(
    tx: &mut TenantTx,
    subject: &Subject,
    connection: Uuid,
) -> Result<(), ApiError> {
    sqlx::query(
        "UPDATE ingest_streams SET detached_at = coalesce(detached_at, now()), \
         unpublished_at = coalesce(unpublished_at, now()), updated_at = now() \
         WHERE owner_id = $1 AND connection_id = $2 AND state = 'removed' \
         AND (detached_at IS NULL OR unpublished_at IS NULL)",
    )
    .bind(subject.pipeline_id)
    .bind(connection)
    .execute(&mut **tx)
    .await
    .map(drop)
    .map_err(sql_error)
}

/// The tables that `planned` reads, each with its connection.
fn tables_of(planned: &Planned) -> Result<BTreeSet<(Uuid, ReadTable)>, ApiError> {
    let reads = reads_of(&planned.run, &planned.sources)?;
    Ok(reads
        .into_iter()
        .flat_map(|(connection, reads)| {
            reads
                .tables
                .into_iter()
                .map(move |table| (connection, table))
        })
        .collect())
}

/// What the live version changes in the streams of a pipeline.
#[derive(Debug, Default, PartialEq, Eq)]
struct Follow<'a> {
    remove: Vec<&'a Stream>,
    /// Detached by a person, and now out of the files too.
    forget: Vec<Uuid>,
    /// The mode is another one.
    change: Vec<(Uuid, &'a str)>,
    add: Vec<(Uuid, &'a ReadTable)>,
}

impl<'a> Follow<'a> {
    fn of(there: &'a [Stream], wanted: &'a BTreeSet<(Uuid, ReadTable)>) -> Self {
        let mut follow = Self::default();
        for stream in there {
            let table = wanted
                .iter()
                .find(|(connection, table)| stream.reads(*connection, table));
            match (table, stream.state == REMOVED) {
                (None, false) => follow.remove.push(stream),
                (None, true) if stream.excluded => follow.forget.push(stream.id),
                (Some((_, table)), false) if table.mode != stream.mode => {
                    follow.change.push((stream.id, table.mode.as_str()));
                }
                _ => {}
            }
        }
        follow.add = wanted
            .iter()
            .filter(|(connection, table)| {
                !there.iter().any(|stream| {
                    (stream.state != REMOVED || stream.excluded) && stream.reads(*connection, table)
                })
            })
            .map(|(connection, table)| (*connection, table))
            .collect();
        follow
    }
}

/// Makes the streams of `subject` those of the version that goes live in `tx`.
pub(crate) async fn follow_plan(
    tx: &mut TenantTx,
    subject: &Subject,
    planned: &Planned,
    by: Uuid,
) -> Result<(), ApiError> {
    let wanted = tables_of(planned)?;
    let there = current(tx, subject).await?;
    let follow = Follow::of(&there, &wanted);
    let cause = Cause::person(by);
    for stream in &follow.remove {
        remove(tx, subject, stream, cause).await?;
    }
    sqlx::query(
        "UPDATE ingest_streams SET excluded = false, updated_at = now() WHERE id = ANY($1)",
    )
    .bind(&follow.forget)
    .execute(&mut **tx)
    .await
    .map_err(sql_error)?;
    for (id, mode) in &follow.change {
        sqlx::query("UPDATE ingest_streams SET mode = $2, updated_at = now() WHERE id = $1")
            .bind(id)
            .bind(mode)
            .execute(&mut **tx)
            .await
            .map_err(sql_error)?;
    }
    for (connection, table) in &follow.add {
        add(tx, subject, (*connection, table), (PENDING, None), cause).await?;
    }
    // A connection that no table is read through any more loses its slot with this deploy, and the publication with it.
    let unread: BTreeSet<Uuid> = there
        .iter()
        .map(|stream| stream.connection)
        .filter(|id| !wanted.iter().any(|(connection, _)| connection == id))
        .collect();
    for connection in unread {
        slot_gone(tx, subject, connection).await?;
    }
    Ok(())
}

/// Ends the streams of a pipeline that is deleted in `tx`, with its slots.
pub(crate) async fn remove_all(
    tx: &mut TenantTx,
    subject: &Subject,
    by: Uuid,
) -> Result<(), ApiError> {
    let there = current(tx, subject).await?;
    for stream in there.iter().filter(|stream| stream.state != REMOVED) {
        remove(tx, subject, stream, Cause::person(by)).await?;
    }
    let connections: BTreeSet<Uuid> = there.iter().map(|stream| stream.connection).collect();
    for connection in connections {
        slot_gone(tx, subject, connection).await?;
    }
    Ok(())
}

/// Makes the streams of a pipeline that is undeleted in `tx`. Its slots went with the deletion, so changes are missing:
/// each one is failed until a person confirms that it is synced again.
pub(crate) async fn restore(
    tx: &mut TenantTx,
    subject: &Subject,
    by: Uuid,
) -> Result<(), ApiError> {
    let deployed: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM pipeline_versions WHERE pipeline_id = $1 AND state = 'live')",
    )
    .bind(subject.pipeline_id)
    .fetch_one(&mut **tx)
    .await
    .map_err(sql_error)?;
    if !deployed {
        return Ok(());
    }
    let (_, planned) = live_plan(tx, subject.pipeline_id).await?;
    let wanted = tables_of(&planned)?;
    let there = current(tx, subject).await?;
    if there.iter().any(|stream| stream.state != REMOVED) {
        return Err(internal("a deleted pipeline still has streams"));
    }
    for (connection, table) in &Follow::of(&there, &wanted).add {
        let state = (FAILED, Some(SLOT_LOST));
        add(tx, subject, (*connection, table), state, Cause::person(by)).await?;
    }
    Ok(())
}

/// Shows the streams of a pipeline as paused, or as waiting for its next run.
pub(crate) async fn pause(
    tx: &mut TenantTx,
    subject: &Subject,
    paused: bool,
    by: Uuid,
) -> Result<(), ApiError> {
    let (from, to): (&[&str], _) = if paused {
        (&[PENDING, SNAPSHOTTING, STREAMING, DEGRADED], PAUSED)
    } else {
        (&[PAUSED], PENDING)
    };
    for stream in current(tx, subject).await? {
        if from.contains(&stream.state.as_str()) {
            bring(tx, subject, &stream, to, None, Cause::person(by)).await?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table(object: &str, mode: &str) -> ReadTable {
        ReadTable {
            object: object.to_owned(),
            target: "orders".to_owned(),
            mode: mode.to_owned(),
        }
    }

    fn stream(id: u128, object: &str, state: &str, excluded: bool) -> Stream {
        Stream {
            id: Uuid::from_u128(id),
            connection: Uuid::from_u128(1),
            object: object.to_owned(),
            target: "orders".to_owned(),
            mode: "snapshot".to_owned(),
            state: state.to_owned(),
            error_class: None,
            excluded,
            detached: false,
            unpublished: false,
            progressed: false,
        }
    }

    #[test]
    fn a_deploy_adds_what_is_new_and_removes_what_is_gone() {
        let there = [
            stream(2, "public.kept", STREAMING, false),
            stream(3, "public.gone", FAILED, false),
        ];
        let wanted = BTreeSet::from([
            (Uuid::from_u128(1), table("public.kept", "changes")),
            (Uuid::from_u128(1), table("public.new", "snapshot")),
        ]);
        let follow = Follow::of(&there, &wanted);
        assert_eq!(follow.remove, [&there[1]]);
        assert_eq!(follow.change, [(Uuid::from_u128(2), "changes")]);
        assert_eq!(follow.forget, Vec::<Uuid>::new());
        assert_eq!(
            follow.add,
            [(Uuid::from_u128(1), &table("public.new", "snapshot"))]
        );
    }

    #[test]
    fn a_detached_table_stays_out_while_the_files_name_it() {
        let there = [stream(2, "public.a", REMOVED, true)];
        let wanted = BTreeSet::from([(Uuid::from_u128(1), table("public.a", "snapshot"))]);
        assert_eq!(Follow::of(&there, &wanted), Follow::default());

        let none = BTreeSet::new();
        assert_eq!(
            Follow::of(&there, &none).forget,
            [Uuid::from_u128(2)],
            "once the files do not name it, adding it again makes a new stream"
        );
    }

    #[test]
    fn a_removed_table_that_comes_back_is_a_new_stream() {
        let there = [stream(2, "public.a", REMOVED, false)];
        let wanted = BTreeSet::from([(Uuid::from_u128(1), table("public.a", "snapshot"))]);
        let follow = Follow::of(&there, &wanted);
        assert_eq!(follow.add.len(), 1);
        assert!(follow.remove.is_empty());
    }

    #[test]
    fn the_same_table_of_another_source_is_another_stream() {
        let there = [stream(2, "public.a", STREAMING, false)];
        let wanted = BTreeSet::from([(Uuid::from_u128(9), table("public.a", "snapshot"))]);
        let follow = Follow::of(&there, &wanted);
        assert_eq!((follow.add.len(), follow.remove.len()), (1, 1));
    }
}
