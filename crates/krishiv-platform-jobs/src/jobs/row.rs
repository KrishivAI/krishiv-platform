// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! A job as the store has it: the columns every read of a job takes, and their API form.

use krishiv_platform_api::time_text;
use krishiv_platform_types::{ApiError, JobId, PlatformId, RunId};
use serde::Deserialize;
use sqlx::Row as _;
use uuid::Uuid;

use super::{principal, stored_definition, team_text};
use crate::api::{Job, JobTeam, RunBrief, run_state_text};
use crate::charge;
use crate::errors::internal;

/// A job row with its current version.
pub(crate) struct Row {
    pub(crate) id: Uuid,
    pub(crate) name: String,
    pub(crate) paused: bool,
    pub(crate) managed_by: String,
    pub(crate) owner: Uuid,
    pub(crate) owner_kind: Option<String>,
    pub(crate) owner_name: Option<String>,
    pub(crate) run_as: Uuid,
    pub(crate) run_as_kind: Option<String>,
    pub(crate) run_as_name: Option<String>,
    pub(crate) owner_team: Option<Uuid>,
    pub(crate) owner_team_name: Option<String>,
    pub(crate) cost_tags: String,
    pub(crate) version: i64,
    pub(crate) created_us: i64,
    pub(crate) updated_us: i64,
    pub(crate) number: i32,
    pub(crate) version_id: Uuid,
    pub(crate) definition: String,
    pub(crate) recent_runs: String,
    pub(crate) last_result: Option<String>,
    pub(crate) next_run_us: Option<i64>,
}

/// A run of [`Row::recent_runs`], as [`ROW_SELECT`] writes it.
#[derive(Deserialize)]
struct StoredBrief {
    id: Uuid,
    state: String,
    queued_us: i64,
}

/// The columns [`Row`] reads, over `jobs j` joined to its current version `v` and the principals. Who reads a job reads
/// its runs, so its last 10 come with it (one read of the index `runs_job` per job), and its last result by the same rule
/// as [`super::LAST_RESULT`] (one read of `runs_job_ended`).
pub(super) const ROW_SELECT: &str = "\
    SELECT j.id, j.name, j.paused, j.managed_by, j.owner_principal, op.kind AS owner_kind, op.name AS owner_name, \
           j.run_as_principal, rp.kind AS run_as_kind, rp.name AS run_as_name, \
           j.owner_team_id, tp.name AS owner_team_name, j.cost_tags::text AS cost_tags, j.version, \
           (extract(epoch FROM j.created_at) * 1000000)::bigint AS created_us, \
           (extract(epoch FROM j.updated_at) * 1000000)::bigint AS updated_us, \
           v.number, v.id AS version_id, v.definition::text AS definition, \
           (SELECT coalesce(json_agg(json_build_object('id', b.id, 'state', b.state, 'queued_us', \
                       (extract(epoch FROM b.queued_at) * 1000000)::bigint) ORDER BY b.queued_at DESC, b.id DESC), '[]') \
            FROM (SELECT r.id, r.state, r.queued_at FROM runs r \
                  WHERE r.org_id = j.org_id AND r.workspace_id = j.workspace_id AND r.job_id = j.id \
                  ORDER BY r.queued_at DESC, r.id DESC LIMIT 10) b)::text AS recent_runs, \
           (SELECT r.state FROM runs r \
            WHERE r.org_id = j.org_id AND r.workspace_id = j.workspace_id AND r.job_id = j.id \
              AND r.ended_at IS NOT NULL AND r.state <> 'skipped' \
            ORDER BY r.ended_at DESC, r.id DESC LIMIT 1) AS last_result, \
            (SELECT (extract(epoch FROM min(t.next_fire_at)) * 1000000)::bigint FROM job_triggers t \
             WHERE t.org_id = j.org_id AND t.workspace_id = j.workspace_id AND t.job_id = j.id AND t.enabled) \
                AS next_run_us \
    FROM jobs j \
    JOIN job_versions v ON v.org_id = j.org_id AND v.workspace_id = j.workspace_id AND v.id = j.current_version_id \
    LEFT JOIN principals op ON op.org_id = j.org_id AND op.id = j.owner_principal \
    LEFT JOIN principals rp ON rp.org_id = j.org_id AND rp.id = j.run_as_principal \
    LEFT JOIN principals tp ON tp.org_id = j.org_id AND tp.id = j.owner_team_id";

pub(crate) fn row_of(r: &sqlx::postgres::PgRow) -> Result<Row, sqlx::Error> {
    Ok(Row {
        id: r.try_get("id")?,
        name: r.try_get("name")?,
        paused: r.try_get("paused")?,
        managed_by: r.try_get("managed_by")?,
        owner: r.try_get("owner_principal")?,
        owner_kind: r.try_get("owner_kind")?,
        owner_name: r.try_get("owner_name")?,
        run_as: r.try_get("run_as_principal")?,
        run_as_kind: r.try_get("run_as_kind")?,
        run_as_name: r.try_get("run_as_name")?,
        owner_team: r.try_get("owner_team_id")?,
        owner_team_name: r.try_get("owner_team_name")?,
        cost_tags: r.try_get("cost_tags")?,
        version: r.try_get("version")?,
        created_us: r.try_get("created_us")?,
        updated_us: r.try_get("updated_us")?,
        number: r.try_get("number")?,
        version_id: r.try_get("version_id")?,
        definition: r.try_get("definition")?,
        recent_runs: r.try_get("recent_runs")?,
        last_result: r.try_get("last_result")?,
        next_run_us: r.try_get("next_run_us")?,
    })
}

/// [`Row::recent_runs`] in the API's form.
fn briefs(text: &str) -> Result<Vec<RunBrief>, ApiError> {
    let stored: Vec<StoredBrief> =
        serde_json::from_str(text).map_err(|_| internal("a job's recent runs do not parse"))?;
    stored
        .into_iter()
        .map(|run| {
            Ok(RunBrief {
                id: RunId::from_uuid(run.id).to_string(),
                state: run_state_text(&run.state).to_owned(),
                queued_at: time_text(run.queued_us)?,
            })
        })
        .collect()
}

pub(crate) fn job_of(row: &Row) -> Result<Job, ApiError> {
    Ok(Job {
        id: JobId::from_uuid(row.id).to_string(),
        name: row.name.clone(),
        current_version: u32::try_from(row.number)
            .map_err(|_| internal("a stored number is out of range"))?,
        definition: stored_definition(&row.definition)?,
        paused: row.paused,
        owner: principal(row.owner, row.owner_kind.as_deref(), row.owner_name.clone()),
        run_as: principal(
            row.run_as,
            row.run_as_kind.as_deref(),
            row.run_as_name.clone(),
        ),
        owner_team: row.owner_team.map(|id| JobTeam {
            id: team_text(id),
            name: row.owner_team_name.clone().unwrap_or_default(),
        }),
        cost_tags: charge::read(&row.cost_tags)?,
        managed_by: row.managed_by.clone(),
        created_at: time_text(row.created_us)?,
        updated_at: time_text(row.updated_us)?,
        recent_runs: briefs(&row.recent_runs)?,
        last_result: row
            .last_result
            .as_deref()
            .map(|state| run_state_text(state).to_owned()),
        next_run_at: row.next_run_us.map(time_text).transpose()?,
        version: row.version,
    })
}
