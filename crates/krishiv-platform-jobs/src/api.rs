// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The routes of this bundle and their bodies.
//!
//! The route entries of the job routes are in [`crate::jobs`], with their handlers; the run routes (`:run`,
//! `:pause`, `:resume`, `/runs…`) are in [`crate::runs`]. Ids cross as `job_…` and `run_…`; a version is named by its number.

use krishiv_platform_types::Currency;
use std::collections::BTreeMap;

use serde::{Deserialize, Deserializer, Serialize};

use crate::definition::JobDefinition;
use crate::model::{AttemptState, RunState};

/// `POST /jobs`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateJob {
    /// Unique in the workspace (case-folded).
    pub name: String,
    /// The definition of version 1.
    #[schema(value_type = Object)]
    pub definition: JobDefinition,
    /// The principal runs execute as (`usr_…` or `sp_…`); the creator when absent. *(Mine, this release:)* only
    /// the creator; another is `403` `KRISHIV_JOB_RUN_AS_NOT_ALLOWED` until `USE` on a service principal is
    /// checked (A2).
    #[serde(default)]
    pub run_as: Option<String>,
    /// The team its cost belongs to (`team_…`): one the caller is in, or any for an admin of the workspace. When absent
    /// or `null`, the workspace's `owner_team.default`; with none and `owner_team.required` on, `400`
    /// `KRISHIV_OWNER_TEAM_REQUIRED`.
    #[serde(default)]
    pub owner_team_id: Option<String>,
    /// Its cost tags. Each key is one that the organization declared.
    #[serde(default)]
    pub cost_tags: BTreeMap<String, String>,
}

/// `PATCH /jobs/{job}`: the fields sent are changed; a `definition` replaces the whole definition (it is not merged
/// into the old one) and makes a new version.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PatchJob {
    /// A new name, unique in the workspace (case-folded).
    #[serde(default)]
    pub name: Option<String>,
    /// The definition of the next version, whole.
    #[serde(default)]
    #[schema(value_type = Option<Object>)]
    pub definition: Option<JobDefinition>,
    /// The principal later runs execute as: only the caller (`usr_…` or `sp_…`), else `403`
    /// `KRISHIV_JOB_RUN_AS_NOT_ALLOWED`. A `definition` for a job that runs as someone else needs it. It makes no
    /// version, and runs already made keep their principal.
    #[serde(default)]
    pub run_as: Option<String>,
    /// The team its cost belongs to, as at a create; `null` takes the team away, or gives the default one where
    /// `owner_team.required` is on. It makes no version, and runs already made keep their team.
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub owner_team_id: Option<Option<String>>,
    /// Cost tags to set, by key; `null` takes one away, and the keys that are not sent stay. It makes no version, and
    /// runs already made keep their tags.
    #[serde(default)]
    pub cost_tags: BTreeMap<String, Option<String>>,
}

/// Reads a field that is there, so that `null` is not the same as a field that is absent.
fn present<'de, D, T>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

/// The team a job's cost belongs to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct JobTeam {
    /// `team_…`.
    pub id: String,
    /// Its name today.
    pub name: String,
}

/// A principal as a job names it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct JobPrincipal {
    /// `person`, `service` or `agent`.
    pub kind: String,
    /// `usr_…`, or `sp_…` for a service principal.
    pub id: String,
    /// Its name today; absent when the principal has no row any more.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub name: Option<String>,
}

/// A run in [`Job::recent_runs`] and [`Job::last_ended_run`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct RunBrief {
    /// `run_…`.
    pub id: String,
    /// The state, as text (see [`Run::state`]).
    pub state: String,
    /// When it was queued.
    pub queued_at: String,
    /// When it ended.
    pub ended_at: Option<String>,
}

/// A job as the API answers it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct Job {
    /// `job_…`.
    pub id: String,
    /// The name.
    pub name: String,
    /// The current version's number.
    pub current_version: u32,
    /// The current version's definition.
    #[schema(value_type = Object)]
    pub definition: JobDefinition,
    /// Whether its triggers are off.
    pub paused: bool,
    /// Who owns it: its creator.
    pub owner: JobPrincipal,
    /// The principal its runs execute as.
    pub run_as: JobPrincipal,
    /// The team its cost belongs to; absent when it has none.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub owner_team: Option<JobTeam>,
    /// Its cost tags, by key. A key that the organization no longer declares can still be here; it does not count.
    pub cost_tags: BTreeMap<String, String>,
    /// `console`, or the project that manages it.
    pub managed_by: String,
    /// When it was created (RFC 3339).
    pub created_at: String,
    /// When it last changed.
    pub updated_at: String,
    /// Its last runs, newest first, at most 10. A new run does not change the job's `version`.
    pub recent_runs: Vec<RunBrief>,
    /// Its run that ended last, a skipped one apart: the one the filters `failing` and `last_result` judge it by. It may
    /// be older than `recent_runs`; null before a run ended.
    pub last_ended_run: Option<RunBrief>,
    /// When its next scheduled run is due (RFC 3339, UTC); null when it is paused or has no schedule.
    pub next_run_at: Option<String>,
    /// The row's version, also the `ETag`; `PATCH` and `DELETE` take it in `If-Match`.
    pub version: i64,
}

/// One version in `GET /jobs/{job}/versions`, newest first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct JobVersion {
    /// The version's number as text: a version is named by its number within its job, so the number is its id.
    pub id: String,
    /// The version's number, from 1.
    pub number: u32,
    /// Its definition.
    #[schema(value_type = Object)]
    pub definition: JobDefinition,
    /// `api` (the only source of this release; `project` and `cli` follow).
    pub source: String,
    /// Who made it (`usr_…` or `sp_…`).
    pub created_by: JobPrincipal,
    /// When (RFC 3339).
    pub created_at: String,
}

/// `POST /jobs/{job}:run`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct RunJob {
    /// Overrides of the definition's parameters, by name; an unknown name is refused.
    #[serde(default)]
    pub parameters: BTreeMap<String, String>,
}

/// `POST /runs/{run}:repair`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct RepairRun {
    /// The keys of the tasks to repair; left out, every task that did not succeed. A named task that succeeded runs only
    /// when it comes after a repaired one. Tasks that never started always run.
    #[serde(default)]
    pub tasks: Option<Vec<String>>,
    /// The job version the repaired tasks run.
    #[serde(default)]
    pub version: RepairVersion,
    /// Repairs a task although the engine has not confirmed that its earlier statements ended: one of them may still
    /// finish, next to the repaired task.
    #[serde(default)]
    pub accept_unfinished: bool,
}

/// The job version a repair runs.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum RepairVersion {
    /// The job's current version, as the principal the job runs as now.
    #[default]
    Current,
    /// The version the run started with, as the principal it started as.
    Original,
}

impl RepairVersion {
    /// Its text in the API.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Current => "current",
            Self::Original => "original",
        }
    }
}

/// A run as the API answers it. States, reasons and kinds cross as text: a value of a newer release reads as
/// `unknown`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct Run {
    /// `run_…`.
    pub id: String,
    /// `job_…`; the job may since be deleted.
    pub job_id: String,
    /// The job's name when the run was made.
    pub job_name: String,
    /// The job version's number; `None` once the job (and so its versions) is deleted.
    pub job_version: Option<u32>,
    /// The number of the version it started with, which a repair with `original` runs; `job_version` is the version
    /// of the last repair. `None` once the job is deleted.
    pub first_job_version: Option<u32>,
    /// The state ([`crate::model::RunState`]).
    pub state: String,
    /// Why it waits, when it does ([`crate::model::WaitReason`]).
    pub wait_reason: Option<String>,
    /// What started it ([`crate::model::TriggerKind`]).
    pub trigger_kind: String,
    /// The logical fire time of a cron run.
    pub fire_time: Option<String>,
    /// The ended runs an event trigger started it for (or, `skipped`, whose end was missed); `None` for other
    /// triggers, and for what a newer release wrote.
    pub trigger_ref: Option<TriggerRef>,
    /// The parameters it runs with: the definition's defaults with the run's overrides.
    pub parameters: BTreeMap<String, String>,
    /// Who asked for it (a manual run); `None` for a trigger's.
    pub actor: Option<JobPrincipal>,
    /// The current repair pass.
    pub repair_pass: u32,
    /// When it was queued.
    pub queued_at: String,
    /// When Dispatch claimed it.
    pub started_at: Option<String>,
    /// When it ended.
    pub ended_at: Option<String>,
    /// What the run's computes cost, at today's rates, in the smallest unit of the operator's currency: its job
    /// compute's whole running time, and its queries' share of other computes. It grows until the usage hours are
    /// final. `None` while a size that ran has no rate, while nothing is charged to the run yet, once its usage hours
    /// are gone (35 days after it was queued), and in the answer of a change (only `GET /runs` and `GET /runs/{run}`
    /// work it out).
    pub cost: Option<i64>,
    /// What `cost` is in, as three capital letters; null when the operator set no currency.
    #[schema(value_type = Option<String>)]
    pub currency: Option<Currency>,
}

#[expect(
    clippy::trivially_copy_pass_by_ref,
    reason = "serde passes a reference"
)]
fn is_zero(count: &u64) -> bool {
    *count == 0
}

/// What an event trigger's run was started for: the ended runs, or the files. What came while the run had not
/// started joined it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct TriggerRef {
    /// `run_…`, at most 100, in the order they ended.
    pub runs: Vec<String>,
    /// The files that arrived, as paths in the volume, at most 100 (a `file_arrived` trigger). Only a run's own page
    /// names them, to who may read the volume.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<String>,
    /// How many files arrived.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub file_count: u64,
    /// The time before which events were removed unread (a `skipped` run with the reason `events_removed`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before: Option<String>,
    /// How many more runs or files there were.
    pub more: u64,
}

/// One attempt in `GET /runs/{run}/tasks`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct Attempt {
    /// `<repair_pass>.<attempt>.<task_key>`: the list's last order field.
    pub id: String,
    /// The task.
    pub task_key: String,
    /// Its kind ([`crate::model::TaskKind`]).
    pub task_kind: String,
    /// The repair pass.
    pub repair_pass: u32,
    /// The attempt in the pass.
    pub attempt: u32,
    /// The state, as text (see [`Run::state`]).
    pub state: String,
    /// The engine's query ids of a SQL task, in order.
    pub query_ids: Vec<String>,
    /// The run that a `run_job` task started.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub child_run_id: Option<String>,
    /// The error class of a failed attempt.
    pub error_class: Option<String>,
    /// When it started.
    pub started_at: Option<String>,
    /// When it ended.
    pub ended_at: Option<String>,
}

/// One line of a log.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct LogLine {
    /// The offset after it: where the next line starts.
    pub offset: u64,
    /// The line as it was stored, a JSON object as text.
    pub line: String,
}

/// `GET /runs/{run}/logs` without `follow`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct LogPage {
    /// The lines, in the order of the log.
    pub items: Vec<LogLine>,
    /// The `after` of the next page.
    pub next_after: u64,
    /// The repair pass of the attempt whose log it is.
    pub repair_pass: u32,
    /// The attempt in the pass.
    pub attempt: u32,
    /// The attempt has ended and no line follows.
    pub ended: bool,
}

/// One move in `GET /runs/{run}/events`, the run's timeline.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct RunEvent {
    /// `seq` as text: the list's last order field.
    pub id: String,
    /// Its number in the run, from 1.
    pub seq: i64,
    /// When it happened.
    pub at: String,
    /// What happened (`run.state`, `task_attempt.state`).
    pub kind: String,
    /// Its detail: ids and states.
    #[schema(value_type = Object)]
    pub detail: serde_json::Value,
}

/// The text the API shows for a stored state: the state itself, or `unknown` for a newer release's value.
#[must_use]
pub fn run_state_text(stored: &str) -> &'static str {
    RunState::parse(stored).map_or("unknown", RunState::as_str)
}

/// As [`run_state_text`], for an attempt.
#[must_use]
pub fn attempt_state_text(stored: &str) -> &'static str {
    AttemptState::parse(stored).map_or("unknown", AttemptState::as_str)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_newer_state_reads_as_unknown() {
        assert_eq!(run_state_text("succeeded"), "succeeded");
        assert_eq!(run_state_text("awaiting_approval_v2"), "unknown");
        assert_eq!(attempt_state_text("lost"), "lost");
    }
}
