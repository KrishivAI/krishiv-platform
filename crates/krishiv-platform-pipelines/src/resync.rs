// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Taking one table out of a pipeline's streams, and syncing one again from the start.
//!
//! Both need the right to manage the pipeline, and both happen in its next run: a run that goes on for good is asked to
//! stop, and the next one begins by itself. To sync again takes two calls. The first says what it costs and changes
//! nothing; the second names the target table and is what the run acts on.

use axum::{
    http::StatusCode,
    response::{IntoResponse as _, Response},
};
use krishiv_platform_api::audited::Attempt;
use krishiv_platform_api::idempotency::{self, Reservation, StoredAnswer};
use krishiv_platform_api::{Caller, HttpError, RouteEntry, store_error, time_text};
use krishiv_platform_store::TenantTx;
use krishiv_platform_store::records::audit::Object;
use krishiv_platform_types::{
    ApiError, ErrorCode, IngestStreamId, PipelineUpdateId, PlatformId as _, ResyncRequestId,
    WorkspaceId,
};
use serde::{Deserialize, Serialize};
use sqlx::Row as _;
use sqlx::postgres::PgRow;
use uuid::Uuid;

use crate::checks::{bad_field, internal, sql_error};
use crate::deploy::subject_of;
use crate::pipelines::{Pipelines, Row, Which, denied};
use crate::record::By;
use crate::runs::time;
use crate::seams::Subject;
use crate::slot_plan::{PlannedSlot, SlotAction, resync_changes, told};
use crate::slot_seams::SlotStanding;
use crate::stream_pages::{IngestStream, stream_by_id, stream_id};
use crate::stream_routes::{CONFIRM_RESYNC, DETACH, RESYNC};
use crate::streams::{Cause, REMOVED, RESYNC_PENDING, Stream, bring, one, remove};

/// The class of a stream that cannot be synced again, as it never had a first copy.
pub const CANNOT_REPLAY: &str = "KRISHIV_INGEST_RESYNC_CANNOT_REPLAY";

/// How long a person can confirm what an estimate said.
const ESTIMATE_HOURS: i32 = 1;

/// The most characters of a reason.
const LONGEST_REASON: usize = 500;

/// Taking a table out of a pipeline's streams.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct DetachStream {
    /// The table in the source, as `schema.table`, to confirm which one.
    pub source_object: String,
    /// Why: 1 to 500 characters, kept in the audit log.
    pub reason: String,
}

/// Asking for a table to be synced again.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct ResyncStream {
    /// Why: 1 to 500 characters, kept in the audit log.
    pub reason: String,
}

/// The yes to what an estimate says.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct ConfirmResync {
    /// The `target_table` of the stream, which is emptied and filled again.
    pub table_name: String,
}

/// What a sync again is expected to cost. A value that is not known is `null`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub(crate) struct ResyncEstimate {
    /// The rows to copy.
    pub rows: Option<i64>,
    /// Their size in the source, in bytes.
    pub bytes: Option<i64>,
    /// How long the last copy of this table took, in seconds.
    pub seconds: Option<i64>,
    /// Whether the history of changes in the target stays.
    pub keeps_history: bool,
}

/// A table to be synced again.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub(crate) struct ResyncRequest {
    /// `rsr_…`.
    pub id: String,
    /// The stream.
    pub stream_id: String,
    /// `estimated`, `expired`, `confirmed`, `running`, `done`, `failed` or `cancelled`. More words may come.
    pub state: String,
    /// What it is expected to cost.
    pub estimate: ResyncEstimate,
    /// What it does with the replication slot on the source. Confirming the request is the yes to it.
    pub slots: Vec<PlannedSlot>,
    /// What to tell a person before the confirmation.
    pub warnings: Vec<String>,
    /// When it was asked for.
    pub created_at: String,
    /// Until when it can be confirmed.
    pub expires_at: String,
    /// When somebody confirmed it.
    pub confirmed_at: Option<String>,
    /// The run that does it.
    pub update_id: Option<String>,
    /// Why it failed.
    pub last_error_class: Option<String>,
}

const REQUEST_SELECT: &str = "SELECT r.id, r.stream_id, r.estimate, r.slots, r.update_id, r.last_error_class, \
     CASE WHEN r.state = 'estimated' AND r.expires_at <= now() THEN 'expired' ELSE r.state END AS state, \
     (extract(epoch FROM r.created_at) * 1000000)::bigint AS created_us, \
     (extract(epoch FROM r.expires_at) * 1000000)::bigint AS expires_us, \
     (extract(epoch FROM r.confirmed_at) * 1000000)::bigint AS confirmed_us FROM resync_requests r WHERE r.id = $1";

/// The slot changes that a request was stored with.
pub(crate) fn slots_in(stored: serde_json::Value) -> Result<Vec<PlannedSlot>, ApiError> {
    serde_json::from_value(stored).map_err(|_| internal("the slots of a sync have another form"))
}

fn shown(row: &PgRow) -> Result<ResyncRequest, ApiError> {
    let at = |column: &str| -> Result<String, ApiError> {
        row.try_get(column).map_err(sql_error).and_then(time_text)
    };
    let id: Uuid = row.try_get("id").map_err(sql_error)?;
    let stream: Uuid = row.try_get("stream_id").map_err(sql_error)?;
    let run: Option<Uuid> = row.try_get("update_id").map_err(sql_error)?;
    let estimate: serde_json::Value = row.try_get("estimate").map_err(sql_error)?;
    let estimate: ResyncEstimate = serde_json::from_value(estimate)
        .map_err(|_| internal("the estimate of a sync has another form"))?;
    let slots = slots_in(row.try_get("slots").map_err(sql_error)?)?;
    Ok(ResyncRequest {
        id: ResyncRequestId::from_uuid(id).to_string(),
        stream_id: IngestStreamId::from_uuid(stream).to_string(),
        state: row.try_get("state").map_err(sql_error)?,
        warnings: warnings(&estimate, &slots),
        slots,
        estimate,
        created_at: at("created_us")?,
        expires_at: at("expires_us")?,
        confirmed_at: time(row, "confirmed_us")?,
        update_id: run.map(|id| PipelineUpdateId::from_uuid(id).to_string()),
        last_error_class: row.try_get("last_error_class").map_err(sql_error)?,
    })
}

fn warnings(estimate: &ResyncEstimate, slots: &[PlannedSlot]) -> Vec<String> {
    let mut said = Vec::new();
    if !estimate.keeps_history {
        said.push("Change history is lost and starts again.".to_owned());
    }
    said.push("Until the copy is done, readers can see an empty or part-filled table.".to_owned());
    let does = |action| slots.iter().any(|slot| slot.action == action);
    if does(SlotAction::Drop) {
        said.push(
            "The replication slot on the source is lost. It is dropped and made again.".to_owned(),
        );
    } else if does(SlotAction::Create) {
        said.push("The replication slot on the source is gone. It is made again.".to_owned());
    }
    said
}

/// A reason without the spaces around it.
fn reason_of(text: &str) -> Result<&str, ApiError> {
    let text = text.trim();
    if text.is_empty() || text.contains('\0') || text.chars().count() > LONGEST_REASON {
        return Err(bad_field("reason", "has 1 to 500 characters, and no NUL"));
    }
    Ok(text)
}

fn gone() -> ApiError {
    ApiError::new(
        ErrorCode::Conflict,
        "This table is no longer read: its stream was removed.",
    )
}

fn stored<T: Serialize>(status: StatusCode, body: &T) -> Result<StoredAnswer, ApiError> {
    serde_json::to_value(body)
        .map(|body| StoredAnswer::new(status, body))
        .map_err(|_| internal("an answer about a stream does not serialize"))
}

/// The names of the object that a call is about, for its audit record.
struct Named {
    kind: &'static str,
    id: Option<String>,
    name: Option<String>,
}

impl Named {
    async fn stream(tx: &mut TenantTx, id: Uuid) -> Result<Self, ApiError> {
        let name: Option<String> =
            sqlx::query_scalar("SELECT source_object FROM ingest_streams WHERE id = $1")
                .bind(id)
                .fetch_optional(&mut **tx)
                .await
                .map_err(sql_error)?;
        Ok(Self {
            kind: "ingest_stream",
            id: name
                .is_some()
                .then(|| IngestStreamId::from_uuid(id).to_string()),
            name,
        })
    }

    async fn request(tx: &mut TenantTx, id: Uuid) -> Result<Self, ApiError> {
        let name: Option<String> = sqlx::query_scalar(
            "SELECT s.source_object FROM resync_requests r JOIN ingest_streams s ON s.org_id = r.org_id \
             AND s.workspace_id = r.workspace_id AND s.id = r.stream_id WHERE r.id = $1",
        )
        .bind(id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(sql_error)?;
        Ok(Self {
            kind: "resync_request",
            id: name
                .is_some()
                .then(|| ResyncRequestId::from_uuid(id).to_string()),
            name,
        })
    }

    fn object(&self) -> Object<'_> {
        Object {
            kind: self.kind,
            id: self.id.as_deref(),
            name: self.name.as_deref(),
        }
    }
}

/// Asks the run of the pipeline that goes on for good to stop, so that the next one takes up what changed. A run with
/// an end is left alone: the change waits for the one after it.
async fn start_anew(tx: &mut TenantTx, subject: &Subject) -> Result<(), ApiError> {
    sqlx::query(
        "UPDATE updates SET cancel_requested_at = now() WHERE pipeline_id = $1 AND ended_at IS NULL \
         AND job_run_id IS NULL AND state NOT IN ('queued', 'waiting') AND cancel_requested_at IS NULL",
    )
    .bind(subject.pipeline_id)
    .execute(&mut **tx)
    .await
    .map(drop)
    .map_err(sql_error)
}

/// The id that `text` is. Anything else names no request.
fn request_id(text: &str) -> Result<Uuid, ApiError> {
    text.parse::<ResyncRequestId>()
        .map(|id| id.as_uuid())
        .map_err(|_| ApiError::not_found())
}

/// The stream of the request `id`.
async fn stream_of_request(tx: &mut TenantTx, id: Uuid) -> Result<Uuid, ApiError> {
    sqlx::query_scalar("SELECT stream_id FROM resync_requests WHERE id = $1")
        .bind(id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(sql_error)?
        .ok_or_else(ApiError::not_found)
}

async fn estimate(tx: &mut TenantTx, stream: Uuid) -> Result<ResyncEstimate, ApiError> {
    let (rows, seconds): (Option<i64>, Option<i64>) = sqlx::query_as(
        "SELECT coalesce(s.rows_total, nullif(s.rows_copied, 0)), \
         (SELECT extract(epoch FROM (d.at - b.at))::bigint FROM ingest_events b \
          JOIN LATERAL (SELECT e.at, e.after FROM ingest_events e WHERE e.stream_id = b.stream_id AND e.seq > b.seq \
           AND e.kind = 'state' ORDER BY e.seq LIMIT 1) d ON d.after = 'streaming' \
          WHERE b.stream_id = s.id AND b.after IN ('snapshotting', 'resyncing') ORDER BY b.seq DESC LIMIT 1) \
         FROM ingest_streams s WHERE s.id = $1",
    )
    .bind(stream)
    .fetch_one(&mut **tx)
    .await
    .map_err(sql_error)?;
    Ok(ResyncEstimate {
        rows,
        bytes: None,
        seconds,
        keeps_history: false,
    })
}

impl Pipelines {
    /// The stream `id`, locked with its pipeline, where `caller` may manage that.
    async fn managed_stream(
        &self,
        tx: &mut TenantTx,
        caller: &Caller,
        ws: Uuid,
        id: Uuid,
        need: &'static str,
    ) -> Result<(Subject, Stream), ApiError> {
        let row: Row = self
            .stream_of(tx, caller, ws, id, Which::LiveLocked)
            .await?;
        if !self.may(caller, "manage", ws, row.owner).await? {
            return Err(denied(need));
        }
        let subject = subject_of(caller.org_id, ws, &row);
        let stream = one(tx, &subject, id)
            .await?
            .ok_or_else(ApiError::not_found)?;
        Ok((subject, stream))
    }

    /// What syncing `stream` again does now with the slot on its source.
    async fn slot_changes(
        &self,
        tx: &mut TenantTx,
        subject: &Subject,
        stream: &Stream,
    ) -> Result<Vec<PlannedSlot>, ApiError> {
        match &self.slots {
            Some(slots) => resync_changes(slots.as_ref(), tx, subject, stream.connection).await,
            None => Ok(Vec::new()),
        }
    }

    /// Takes one table out of the streams of its pipeline. The others go on, and the target table stays.
    pub(crate) async fn detach(
        &self,
        by: By,
        ws: Uuid,
        stream: &str,
        body: DetachStream,
        reservation: Option<Reservation>,
    ) -> Result<Response, ApiError> {
        let id = stream_id(stream)?;
        let mut tx = self
            .store
            .workspace(by.caller.org_id, ws)
            .await
            .map_err(store_error)?;
        let named = Named::stream(&mut tx, id).await?;
        let mut attempt = Attempt::begin(tx).await.map_err(|HttpError(e)| e)?;
        let made = self
            .detach_in(attempt.tx(), &by, (ws, id), &body, reservation.as_ref())
            .await;
        let answer = by.end(attempt, &DETACH, named.object(), made).await?;
        Ok(answer.into_response())
    }

    async fn detach_in(
        &self,
        tx: &mut TenantTx,
        by: &By,
        (ws, id): (Uuid, Uuid),
        body: &DetachStream,
        reservation: Option<&Reservation>,
    ) -> Result<StoredAnswer, ApiError> {
        let need = "Taking a table out of this pipeline needs the right to manage it.";
        let (subject, stream) = self.managed_stream(tx, &by.caller, ws, id, need).await?;
        let reason = reason_of(&body.reason)?;
        if body.source_object != stream.object {
            return Err(bad_field(
                "source_object",
                "is not the table of this stream",
            ));
        }
        // A repeat finds it removed and changes nothing.
        if stream.state != REMOVED {
            remove(tx, &subject, &stream, Cause::person(by.caller.principal_id)).await?;
            // The files still name the table: without the mark, a deploy of them would add it again.
            sqlx::query("UPDATE ingest_streams SET excluded = true WHERE id = $1")
                .bind(id)
                .execute(&mut **tx)
                .await
                .map_err(sql_error)?;
            start_anew(tx, &subject).await?;
            let details = [("before", stream.state.as_str()), ("reason", reason)];
            let object = (IngestStreamId::from_uuid(id).to_string(), &stream.object);
            self.noted(tx, by, &DETACH, "ingest_stream", object, &details)
                .await?;
        }
        let shown: IngestStream = stream_by_id(tx, id).await?;
        let answer = stored(StatusCode::ACCEPTED, &shown)?;
        idempotency::store_answer(tx, reservation, &answer).await?;
        Ok(answer)
    }

    async fn noted(
        &self,
        tx: &mut TenantTx,
        by: &By,
        entry: &'static RouteEntry,
        kind: &'static str,
        (id, name): (String, &String),
        details: &[(&str, &str)],
    ) -> Result<(), ApiError> {
        let object = Object {
            kind,
            id: Some(&id),
            name: Some(name),
        };
        by.object(tx, entry, object, details).await
    }

    /// Says what it costs to sync a table again. Nothing happens before the answer is confirmed.
    pub(crate) async fn ask_resync(
        &self,
        by: By,
        ws: Uuid,
        stream: &str,
        body: ResyncStream,
        reservation: Option<Reservation>,
    ) -> Result<Response, ApiError> {
        let id = stream_id(stream)?;
        let mut tx = self
            .store
            .workspace(by.caller.org_id, ws)
            .await
            .map_err(store_error)?;
        let named = Named::stream(&mut tx, id).await?;
        let mut attempt = Attempt::begin(tx).await.map_err(|HttpError(e)| e)?;
        let made = self
            .ask_resync_in(attempt.tx(), &by, (ws, id), &body, reservation.as_ref())
            .await;
        let answer = by.end(attempt, &RESYNC, named.object(), made).await?;
        Ok(answer.into_response())
    }

    async fn ask_resync_in(
        &self,
        tx: &mut TenantTx,
        by: &By,
        (ws, id): (Uuid, Uuid),
        body: &ResyncStream,
        reservation: Option<&Reservation>,
    ) -> Result<StoredAnswer, ApiError> {
        let need = "Syncing a table of this pipeline again needs the right to manage it.";
        let (subject, stream) = self.managed_stream(tx, &by.caller, ws, id, need).await?;
        let reason = reason_of(&body.reason)?;
        if stream.state == REMOVED {
            return Err(gone());
        }
        if stream.mode == "changes" {
            return Err(ApiError::new(
                ErrorCode::NotReady,
                "This table is read without a first copy, so there is nothing to sync it from again.",
            )
            .with_class(CANNOT_REPLAY, None)
            .with_hint(
                "Change its mode to `snapshot_then_changes` and deploy the pipeline, then ask again.",
            ));
        }
        no_open_request(tx, id).await?;
        let estimate = serde_json::to_value(estimate(tx, id).await?)
            .map_err(|_| internal("an estimate does not serialize"))?;
        let slots = serde_json::to_value(self.slot_changes(tx, &subject, &stream).await?)
            .map_err(|_| internal("the slots of a sync do not serialize"))?;
        let request = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO resync_requests (org_id, workspace_id, id, stream_id, state, reason, estimate, slots, \
             requested_by, expires_at) \
             VALUES ($1, $2, $3, $4, 'estimated', $5, $6, $7, $8, now() + make_interval(hours => $9))",
        )
        .bind(subject.org_id)
        .bind(ws)
        .bind(request)
        .bind(id)
        .bind(reason)
        .bind(estimate)
        .bind(slots)
        .bind(by.caller.principal_id)
        .bind(ESTIMATE_HOURS)
        .execute(&mut **tx)
        .await
        .map_err(sql_error)?;
        let text = ResyncRequestId::from_uuid(request).to_string();
        let object = (IngestStreamId::from_uuid(id).to_string(), &stream.object);
        let details = [("request_id", text.as_str()), ("reason", reason)];
        self.noted(tx, by, &RESYNC, "ingest_stream", object, &details)
            .await?;
        let shown = request_in(tx, request).await?;
        let answer = stored(StatusCode::CREATED, &shown)?.location(format!(
            "/api/v1/w/{}/resync-requests/{text}",
            WorkspaceId::from_uuid(ws)
        ));
        idempotency::store_answer(tx, reservation, &answer).await?;
        Ok(answer)
    }

    /// A request to sync a table again, and how far it is.
    pub(crate) async fn resync_request(
        &self,
        caller: &Caller,
        ws: Uuid,
        request: &str,
    ) -> Result<ResyncRequest, ApiError> {
        let id = request_id(request)?;
        let mut tx = self
            .store
            .workspace(caller.org_id, ws)
            .await
            .map_err(store_error)?;
        let stream = stream_of_request(&mut tx, id).await?;
        let row = self
            .stream_of(&mut tx, caller, ws, stream, Which::Live)
            .await?;
        if !self.may(caller, "manage", ws, row.owner).await? {
            return Err(denied(
                "Seeing this request needs the right to manage the pipeline.",
            ));
        }
        let shown = request_in(&mut tx, id).await?;
        tx.rollback().await.map_err(store_error)?;
        Ok(shown)
    }

    /// Syncs a table again, as the request says. The next run does it.
    pub(crate) async fn confirm_resync(
        &self,
        by: By,
        ws: Uuid,
        request: &str,
        body: ConfirmResync,
        reservation: Option<Reservation>,
    ) -> Result<Response, ApiError> {
        let id = request_id(request)?;
        let mut tx = self
            .store
            .workspace(by.caller.org_id, ws)
            .await
            .map_err(store_error)?;
        let named = Named::request(&mut tx, id).await?;
        let mut attempt = Attempt::begin(tx).await.map_err(|HttpError(e)| e)?;
        let made = self
            .confirm_in(attempt.tx(), &by, (ws, id), &body, reservation.as_ref())
            .await;
        let answer = by
            .end(attempt, &CONFIRM_RESYNC, named.object(), made)
            .await?;
        Ok(answer.into_response())
    }

    async fn confirm_in(
        &self,
        tx: &mut TenantTx,
        by: &By,
        (ws, id): (Uuid, Uuid),
        body: &ConfirmResync,
        reservation: Option<&Reservation>,
    ) -> Result<StoredAnswer, ApiError> {
        let person = by.caller.principal_id;
        let stream = stream_of_request(tx, id).await?;
        let need = "Syncing a table of this pipeline again needs the right to manage it.";
        let (subject, stream) = self
            .managed_stream(tx, &by.caller, ws, stream, need)
            .await?;
        if body.table_name != stream.target {
            return Err(bad_field(
                "table_name",
                "is not the target table of this stream",
            ));
        }
        let (state, late, said): (String, bool, serde_json::Value) = sqlx::query_as(
            "SELECT state, expires_at <= now(), slots FROM resync_requests WHERE id = $1 FOR UPDATE",
        )
        .bind(id)
        .fetch_one(&mut **tx)
        .await
        .map_err(sql_error)?;
        if state != "estimated" {
            return Err(ApiError::new(
                ErrorCode::Conflict,
                "This request was confirmed already, or is over.",
            ));
        }
        if late {
            return Err(
                ApiError::new(ErrorCode::Conflict, "This request is too old to confirm.")
                    .with_hint(
                        "Ask again for the table to be synced, and confirm the new estimate.",
                    ),
            );
        }
        if stream.state == REMOVED {
            return Err(gone());
        }
        no_open_request(tx, stream.id).await?;
        let changes = self.slot_changes(tx, &subject, &stream).await?;
        told(&changes, &slots_in(said)?)?;
        // A lost slot is of no use to any table, so the person who confirms this drops it.
        if let Some(slots) = &self.slots {
            for slot in slots.of_pipeline(tx, &subject).await? {
                if slot.connection_id == stream.connection && slot.standing == SlotStanding::Lost {
                    slots.begin_drop(tx, &subject, slot.id, person).await?;
                }
            }
        }
        sqlx::query(
            "UPDATE resync_requests SET state = 'confirmed', confirmed_by = $2, confirmed_at = now(), \
             version = version + 1, updated_at = now() WHERE id = $1",
        )
        .bind(id)
        .bind(person)
        .execute(&mut **tx)
        .await
        .map_err(sql_error)?;
        bring(
            tx,
            &subject,
            &stream,
            RESYNC_PENDING,
            None,
            Cause::person(person),
        )
        .await?;
        start_anew(tx, &subject).await?;
        let text = IngestStreamId::from_uuid(stream.id).to_string();
        let object = (ResyncRequestId::from_uuid(id).to_string(), &stream.object);
        let details = [("stream_id", text.as_str()), ("target", &stream.target)];
        self.noted(tx, by, &CONFIRM_RESYNC, "resync_request", object, &details)
            .await?;
        let shown = request_in(tx, id).await?;
        let answer = stored(StatusCode::ACCEPTED, &shown)?;
        idempotency::store_answer(tx, reservation, &answer).await?;
        Ok(answer)
    }
}

async fn request_in(tx: &mut TenantTx, request: Uuid) -> Result<ResyncRequest, ApiError> {
    let row = sqlx::query(REQUEST_SELECT)
        .bind(request)
        .fetch_one(&mut **tx)
        .await
        .map_err(sql_error)?;
    shown(&row)
}

/// Refuses while a sync of `stream` is confirmed and not over. The caller holds the pipeline's row.
async fn no_open_request(tx: &mut TenantTx, stream: Uuid) -> Result<(), ApiError> {
    let open: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM resync_requests WHERE stream_id = $1 AND state IN ('confirmed', 'running'))",
    )
    .bind(stream)
    .fetch_one(&mut **tx)
    .await
    .map_err(sql_error)?;
    if open {
        return Err(ApiError::new(
            ErrorCode::Conflict,
            "This table is being synced again already.",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::slot_plan::PublicationMode;

    #[test]
    fn a_reason_says_something_and_has_a_limit() {
        assert_eq!(
            reason_of("  the key changed ").ok(),
            Some("the key changed")
        );
        for bad in ["", " \n ", "a\0b", &"é".repeat(LONGEST_REASON + 1)] {
            assert!(reason_of(bad).is_err(), "{bad:?}");
        }
        assert!(reason_of(&"é".repeat(LONGEST_REASON)).is_ok());
    }

    #[test]
    fn a_person_is_told_what_is_lost() {
        let estimate = ResyncEstimate {
            rows: None,
            bytes: None,
            seconds: None,
            keeps_history: false,
        };
        let said = warnings(&estimate, &[]);
        assert_eq!(said.len(), 2, "{said:?}");
        let change = |action| PlannedSlot {
            action,
            connection_id: "con".to_owned(),
            slot_name: "krishiv_a".to_owned(),
            publication: "krishiv_a".to_owned(),
            publication_mode: PublicationMode::Managed,
            server: "db.example.com:5432".to_owned(),
            database: "shop".to_owned(),
            tables: Vec::new(),
            wal_limit_bytes: None,
        };
        let create = change(SlotAction::Create);
        let said = warnings(&estimate, &[change(SlotAction::Drop), create.clone()]);
        assert!(said[2].contains("dropped and made again"), "{said:?}");
        let said = warnings(&estimate, &[create]);
        assert!(said[2].contains("gone"), "{said:?}");
        let kept = ResyncEstimate {
            keeps_history: true,
            ..estimate
        };
        assert!(
            !warnings(&kept, &[])
                .iter()
                .any(|text| text.contains("history"))
        );
    }
}
