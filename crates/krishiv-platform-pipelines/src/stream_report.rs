// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What the engine's run says about its slots and streams, written into their records.
//!
//! The same report comes at every step until the run is over, so each part of it is written once and a repeat changes
//! nothing. A report about a stream of another pipeline is left out.

use std::sync::Arc;

use krishiv_platform_store::TenantTx;
use krishiv_platform_types::ApiError;
use uuid::Uuid;

use crate::checks::sql_error;
use crate::seams::{EngineRun, Subject};
use crate::slot_seams::{Slots, StreamPhase, StreamReport};
use crate::streams::{
    Cause, DEGRADED, FAILED, PAUSED, REMOVED, RESYNC_PENDING, RESYNCING, SNAPSHOTTING, STREAMING,
    Stream, bring, end_requests, fail, found, note, one,
};

/// The class of a stream that the engine failed without saying why.
const STREAM_FAILED: &str = "KRISHIV_INGEST_STREAM_FAILED";

/// Writes down what `engine`, the run `run` of `subject`, says about slots and streams.
pub(crate) async fn take(
    slots: Option<&Arc<dyn Slots>>,
    tx: &mut TenantTx,
    subject: &Subject,
    run: Uuid,
    engine: &EngineRun,
) -> Result<(), ApiError> {
    if let Some(slots) = slots {
        for report in &engine.slots {
            slots.reported(tx, subject, report).await?;
        }
        if !engine.streams.is_empty() {
            slots.reading(tx, subject, true).await?;
        }
    }
    for report in &engine.streams {
        let Some(stream) = one(tx, subject, report.stream_id).await? else {
            continue;
        };
        if stream.state == REMOVED {
            left(tx, subject, &stream, report, run).await?;
        } else {
            mirror(tx, &stream, report).await?;
            step(tx, subject, &stream, report, run).await?;
        }
    }
    Ok(())
}

/// The engine took a removed stream out of the slot's record, or its table out of the publication.
async fn left(
    tx: &mut TenantTx,
    subject: &Subject,
    stream: &Stream,
    report: &StreamReport,
    run: Uuid,
) -> Result<(), ApiError> {
    let steps = [
        (
            report.detached && !stream.detached,
            "detached",
            "UPDATE ingest_streams SET detached_at = now(), updated_at = now() WHERE id = $1",
        ),
        (
            report.unpublished && !stream.unpublished,
            "unpublished",
            "UPDATE ingest_streams SET unpublished_at = now(), updated_at = now() WHERE id = $1",
        ),
    ];
    for (new, kind, sql) in steps {
        if new {
            sqlx::query(sql)
                .bind(stream.id)
                .execute(&mut **tx)
                .await
                .map_err(sql_error)?;
            note(tx, subject, stream.id, kind, (None, None), Cause::run(run)).await?;
        }
    }
    Ok(())
}

/// Writes down where a stream is. This is no change of its state, so nobody is told.
async fn mirror(tx: &mut TenantTx, stream: &Stream, report: &StreamReport) -> Result<(), ApiError> {
    sqlx::query(
        "UPDATE ingest_streams s SET position_display = n.position, position_commit = n.commit, lag_seconds = n.lag, \
         lag_bytes = n.bytes, rows_copied = n.copied, rows_total = n.total, updated_at = now() \
         FROM (SELECT coalesce($2, o.position_display) AS position, \
         coalesce(timestamptz 'epoch' + $3::bigint * interval '1 microsecond', o.position_commit) AS commit, \
         $4::bigint AS lag, $5::bigint AS bytes, coalesce($6::bigint, o.rows_copied) AS copied, \
         coalesce($7::bigint, o.rows_total) AS total FROM ingest_streams o WHERE o.id = $1) n \
         WHERE s.id = $1 AND (s.position_display, s.position_commit, s.lag_seconds, s.lag_bytes, s.rows_copied, \
         s.rows_total) IS DISTINCT FROM (n.position, n.commit, n.lag, n.bytes, n.copied, n.total)",
    )
    .bind(stream.id)
    .bind(&report.position)
    .bind(report.committed_us)
    .bind(report.lag_seconds)
    .bind(report.lag_bytes)
    .bind(report.rows_copied)
    .bind(report.rows_total)
    .execute(&mut **tx)
    .await
    .map(drop)
    .map_err(sql_error)
}

/// The state that `phase` brings a stream in `state` to.
fn next(state: &str, phase: StreamPhase) -> Option<&'static str> {
    match (state, phase) {
        // It was asked for during this run, which knows nothing of it and goes on as before.
        (RESYNC_PENDING, _) => None,
        (_, StreamPhase::Failed) => Some(FAILED),
        // The run under way goes to its end, and the copy of a sync ends with its own report.
        (PAUSED | RESYNCING, _) => None,
        (_, StreamPhase::Snapshotting) => Some(SNAPSHOTTING),
        (_, StreamPhase::Streaming) => Some(STREAMING),
        (_, StreamPhase::Degraded) => Some(DEGRADED),
    }
}

async fn step(
    tx: &mut TenantTx,
    subject: &Subject,
    stream: &Stream,
    report: &StreamReport,
    run: Uuid,
) -> Result<(), ApiError> {
    let cause = Cause::run(run);
    if let Some(request) = report.resynced
        && stream.state == RESYNCING
    {
        let ours: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM resync_requests WHERE id = $1 AND stream_id = $2 AND state = 'running')",
        )
        .bind(request)
        .bind(stream.id)
        .fetch_one(&mut **tx)
        .await
        .map_err(sql_error)?;
        if ours {
            end_requests(tx, stream.id, "done", None).await?;
            // A failure after the copy is a failure of the stream, not of the sync.
            if report.phase != Some(StreamPhase::Failed) {
                return bring(tx, subject, stream, STREAMING, None, cause).await;
            }
        }
    }
    let Some(state) = report.phase.and_then(|phase| next(&stream.state, phase)) else {
        return Ok(());
    };
    if state == FAILED {
        let error = report.error.clone().unwrap_or_else(|| found(STREAM_FAILED));
        return fail(tx, subject, stream, &error, cause).await;
    }
    let error = report.error.as_ref().filter(|_| state == DEGRADED);
    bring(tx, subject, stream, state, error, cause).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::streams::PENDING;

    #[test]
    fn a_run_moves_a_stream_on() {
        for (phase, state) in [
            (StreamPhase::Snapshotting, SNAPSHOTTING),
            (StreamPhase::Streaming, STREAMING),
            (StreamPhase::Degraded, DEGRADED),
            (StreamPhase::Failed, FAILED),
        ] {
            assert_eq!(next(PENDING, phase), Some(state));
        }
    }

    #[test]
    fn a_paused_stream_only_fails() {
        assert_eq!(next(PAUSED, StreamPhase::Streaming), None);
        assert_eq!(next(PAUSED, StreamPhase::Failed), Some(FAILED));
    }

    #[test]
    fn a_sync_that_was_just_confirmed_is_not_touched_by_the_run_before_it() {
        for phase in [StreamPhase::Streaming, StreamPhase::Failed] {
            assert_eq!(next(RESYNC_PENDING, phase), None);
        }
        assert_eq!(next(RESYNCING, StreamPhase::Snapshotting), None);
    }
}
