// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The one statement that makes a run.
//!
//! A run started by hand, the run of a fire and the run of a backfill's step go through here, so all take the owner team and the cost tags of the
//! job in the same way: a **copy** at the insert, which a later change of the job does not touch. A repair works on the
//! run that is there and keeps its copy.

use jiff::Timestamp;
use krishiv_platform_store::StoreError;
use sqlx::PgConnection;
use uuid::Uuid;

use crate::model::{RunState, TriggerKind};

/// A run that is about to be made.
pub(crate) struct NewRun<'a> {
    pub org_id: Uuid,
    pub workspace_id: Uuid,
    pub job_id: Uuid,
    pub job_name: &'a str,
    pub job_version_id: Uuid,
    /// The principal it executes as.
    pub run_as: Uuid,
    pub parameters: serde_json::Value,
    pub start: Start<'a>,
}

/// What starts the run.
pub(crate) enum Start<'a> {
    /// A call.
    Manual {
        actor: Uuid,
        idempotency_key: Option<&'a str>,
    },
    /// A trigger's fire.
    Fire {
        trigger_id: Uuid,
        kind: TriggerKind,
        /// The fire's time, stored to the second; an event's run has none.
        at: Option<Timestamp>,
        /// The events that started it.
        trigger_ref: Option<&'a serde_json::Value>,
        overlap_outcome: Option<&'a str>,
        /// Why the run is skipped; `None` for one that is queued.
        skip: Option<&'a str>,
    },
    /// A step of a backfill, from `from` to `to`.
    Backfill {
        backfill_id: Uuid,
        actor: Uuid,
        from: Timestamp,
        to: Timestamp,
    },
}

/// The columns that only one kind of start fills.
struct Columns<'a> {
    priority: &'static str,
    actor: Option<Uuid>,
    idempotency_key: Option<&'a str>,
    trigger_id: Option<Uuid>,
    /// The fire's time, in microseconds since the epoch, as the two below.
    at: Option<i64>,
    trigger_ref: Option<&'a serde_json::Value>,
    overlap_outcome: Option<&'a str>,
    skip: Option<&'a str>,
    backfill_id: Option<Uuid>,
    step_start: Option<i64>,
    step_end: Option<i64>,
}

impl Default for Columns<'_> {
    fn default() -> Self {
        Self {
            priority: "live",
            actor: None,
            idempotency_key: None,
            trigger_id: None,
            at: None,
            trigger_ref: None,
            overlap_outcome: None,
            skip: None,
            backfill_id: None,
            step_start: None,
            step_end: None,
        }
    }
}

const INSERT: &str = "INSERT INTO runs (org_id, workspace_id, id, job_id, job_name, job_version_id, state, \
            trigger_kind, run_as_principal, parameters, actor_principal, idempotency_key, trigger_id, fire_time, \
            overlap_outcome, skip_reason, trigger_ref, priority, backfill_id, step_start, step_end, ended_at, \
            queued_at, owner_team_id, cost_tags) \
     SELECT $1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, \
            to_timestamp($14::bigint / 1000000.0), $15, $16, $17, $18, $19, \
            to_timestamp($20::bigint / 1000000.0), to_timestamp($21::bigint / 1000000.0), \
            CASE WHEN $16::text IS NOT NULL THEN now() END, clock_timestamp(), \
            j.owner_team_id, coalesce(j.cost_tags, '{}') \
     FROM (SELECT) one LEFT JOIN jobs j ON j.org_id = $1 AND j.workspace_id = $2 AND j.id = $4 \
     ON CONFLICT (org_id, workspace_id, trigger_id, fire_time) DO NOTHING RETURNING id";

/// Inserts the run, `queued` or `skipped`. `None` when the fire has its run already (the unique key on trigger and
/// fire time); any other start has no such key.
pub(crate) async fn insert(
    conn: &mut PgConnection,
    run: NewRun<'_>,
) -> Result<Option<Uuid>, StoreError> {
    let (kind, columns) = match run.start {
        Start::Manual {
            actor,
            idempotency_key,
        } => (
            TriggerKind::Manual,
            Columns {
                actor: Some(actor),
                idempotency_key,
                ..Columns::default()
            },
        ),
        Start::Fire {
            trigger_id,
            kind,
            at,
            trigger_ref,
            overlap_outcome,
            skip,
        } => (
            kind,
            Columns {
                trigger_id: Some(trigger_id),
                at: at.map(|at| at.as_second() * 1_000_000),
                trigger_ref,
                overlap_outcome,
                skip,
                ..Columns::default()
            },
        ),
        Start::Backfill {
            backfill_id,
            actor,
            from,
            to,
        } => (
            TriggerKind::Backfill,
            Columns {
                priority: "backfill",
                actor: Some(actor),
                at: Some(from.as_microsecond()),
                backfill_id: Some(backfill_id),
                step_start: Some(from.as_microsecond()),
                step_end: Some(to.as_microsecond()),
                ..Columns::default()
            },
        ),
    };
    let state = if columns.skip.is_some() {
        RunState::Skipped
    } else {
        RunState::Queued
    };
    Ok(sqlx::query_scalar(INSERT)
        .bind(run.org_id)
        .bind(run.workspace_id)
        .bind(Uuid::now_v7())
        .bind(run.job_id)
        .bind(run.job_name)
        .bind(run.job_version_id)
        .bind(state.as_str())
        .bind(kind.as_str())
        .bind(run.run_as)
        .bind(run.parameters)
        .bind(columns.actor)
        .bind(columns.idempotency_key)
        .bind(columns.trigger_id)
        .bind(columns.at)
        .bind(columns.overlap_outcome)
        .bind(columns.skip)
        .bind(columns.trigger_ref)
        .bind(columns.priority)
        .bind(columns.backfill_id)
        .bind(columns.step_start)
        .bind(columns.step_end)
        .fetch_optional(conn)
        .await?)
}
