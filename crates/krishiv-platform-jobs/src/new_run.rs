// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The one statement that makes a run.
//!
//! A run started by hand and the run of a fire go through here, so both take the owner team and the cost tags of the
//! job in the same way: a **copy** at the insert, which a later change of the job does not touch. A repair works on the
//! run that is there and keeps its copy.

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
        /// The fire's time, in seconds since the epoch.
        at: i64,
        overlap_outcome: Option<&'a str>,
        /// Why the run is skipped; `None` for one that is queued.
        skip: Option<&'a str>,
    },
}

/// The columns that only one kind of start fills.
#[derive(Default)]
struct Columns<'a> {
    actor: Option<Uuid>,
    idempotency_key: Option<&'a str>,
    trigger_id: Option<Uuid>,
    at: Option<i64>,
    overlap_outcome: Option<&'a str>,
    skip: Option<&'a str>,
}

const INSERT: &str = "INSERT INTO runs (org_id, workspace_id, id, job_id, job_name, job_version_id, state, \
            trigger_kind, run_as_principal, parameters, actor_principal, idempotency_key, trigger_id, fire_time, \
            overlap_outcome, skip_reason, ended_at, queued_at, owner_team_id, cost_tags) \
     SELECT $1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, to_timestamp($14::bigint), $15, $16, \
            CASE WHEN $16::text IS NOT NULL THEN now() END, clock_timestamp(), \
            j.owner_team_id, coalesce(j.cost_tags, '{}') \
     FROM (SELECT) one LEFT JOIN jobs j ON j.org_id = $1 AND j.workspace_id = $2 AND j.id = $4 \
     ON CONFLICT (org_id, workspace_id, trigger_id, fire_time) DO NOTHING RETURNING id";

/// Inserts the run, `queued` or `skipped`. `None` when the fire has its run already (the unique key on trigger and
/// fire time); a run started by hand has no such key.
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
            at,
            overlap_outcome,
            skip,
        } => (
            TriggerKind::Cron,
            Columns {
                trigger_id: Some(trigger_id),
                at: Some(at),
                overlap_outcome,
                skip,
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
        .fetch_optional(conn)
        .await?)
}
