// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The bodies of the pipelines API.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use krishiv_platform_types::PipelineUpdateId;

use crate::seams::{DatasetClass, DatasetKind, Decision};

/// One file of a pipeline.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PipelineFile {
    /// Its path from the root of the pipeline, such as `transformations/orders.sql`. It ends in `.sql`, `.py`, `.yml` or
    /// `.yaml`.
    pub path: String,
    /// Its text.
    pub content: String,
}

/// A pipeline to make.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CreatePipeline {
    /// The name, 1 to 128 characters, which no other pipeline of the workspace has.
    pub name: String,
    /// What the pipeline is for, at most 1,024 characters.
    #[serde(default)]
    pub description: String,
    /// Its files, with the project file `spark-pipeline.yml` at the root. Without them the pipeline starts from a small
    /// example project. Where the project file names no `storage`, the workspace's own folder is written into it.
    #[serde(default)]
    pub files: Option<Vec<PipelineFile>>,
}

/// What to change of a pipeline. An absent field stays as it is.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PatchPipeline {
    /// The new name.
    #[serde(default)]
    pub name: Option<String>,
    /// The new description.
    #[serde(default)]
    pub description: Option<String>,
    /// All files of the next version: a file that is not here is not in it. The `storage` of the project file cannot
    /// change.
    #[serde(default)]
    pub files: Option<Vec<PipelineFile>>,
}

/// A person, service principal or agent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct PipelinePrincipal {
    /// `person`, `service` or `agent`.
    pub kind: String,
    /// The id, `usr_…` or `sp_…`.
    pub id: String,
    /// The name, absent for one that is gone.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub name: Option<String>,
}

/// A pipeline.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct Pipeline {
    /// The id, `pl_…`.
    pub id: String,
    /// The name.
    pub name: String,
    /// What the pipeline is for.
    pub description: String,
    /// The folder of its state. It is the pipeline's identity and never changes.
    pub storage: String,
    /// `console`, or `project:<id>` for a pipeline that a deployed project manages.
    pub managed_by: String,
    /// How it runs: `triggered`, on a schedule or on demand, or `continuous`, all the time.
    pub mode: String,
    /// The number of its newest saved version.
    pub current_version: u32,
    /// Whether it may run: `active`, `paused`, `stopped`, or `awaiting_owner` until its new owner starts it. Only on a
    /// pipeline that was deployed.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub state: Option<String>,
    /// Who owns it.
    pub owner: PipelinePrincipal,
    /// Whose rights it reads and writes with: always the owner.
    pub run_as: PipelinePrincipal,
    /// When it was made, RFC 3339 in UTC.
    pub created_at: String,
    /// When it last changed, RFC 3339 in UTC.
    pub updated_at: String,
    /// When it was deleted, RFC 3339 in UTC: only on a deleted pipeline.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub deleted_at: Option<String>,
    /// What it is a copy of: only on a copy.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub copy: Option<PipelineCopy>,
    /// The version of this record, for `If-Match`. It is not the version of the files.
    pub version: u64,
}

/// What makes a pipeline a copy of another.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct PipelineCopy {
    /// The pipeline it was made from, `pl_…`.
    pub of: String,
    /// `per_user` for a person's own copy, `per_pr` for the copy of a pull request.
    pub kind: String,
    /// The number of the pull request: only on a `per_pr` copy.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub pr: Option<u32>,
    /// How much of the production data it reads: absent when it reads all of it.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub sampled: Option<PipelineSample>,
    /// When it was last deployed or changed, RFC 3339 in UTC.
    pub last_update_at: String,
    /// When it is deleted with its schemas, RFC 3339 in UTC.
    pub expires_at: String,
}

/// The part of the production data that a copy reads.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PipelineSample {
    /// The share of the rows of each input, in percent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false, value_type = Option<f64>)]
    pub percent: Option<serde_json::Number>,
    /// Only the rows from this time on, RFC 3339.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub since: Option<String>,
}

/// How what a copy has deployed differs from what its pipeline has. It never holds values of rows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct PipelineDiff {
    /// The pipeline it was made from, `pl_…`.
    pub of: String,
    /// Whether another version of that pipeline is live by now than the one the copy's files were compared with. The
    /// `change` of a dataset is then the one of that earlier version; a deploy of the copy compares again.
    pub production_moved: bool,
    /// How much of the production data the copy reads: absent when it reads all of it. With it there are no row counts.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub sampled: Option<PipelineSample>,
    /// What the list leaves out. The same sentence every time, also when nothing was left out.
    pub note: String,
    /// The datasets that the copy builds or no longer has, by name: those with tables that the caller may read, both
    /// the copy's and production's.
    pub datasets: Vec<DatasetDiff>,
}

/// One dataset in a copy and in production.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct DatasetDiff {
    /// Its name in production.
    pub name: String,
    /// The table that the copy writes instead: absent when the copy's files no longer have the dataset.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub copy: Option<String>,
    /// How its definition changed. `unchanged` for one that is built because it reads a changed one, or was chosen.
    pub change: DatasetClass,
    /// The columns that differ, by name. Empty when only one side has the dataset.
    pub columns: Vec<ColumnDiff>,
    /// How many rows its tables have: absent when that is not known for each of them, or when the caller may not read
    /// every row.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub rows: Option<RowCounts>,
}

/// How a column of a copy differs from production.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ColumnChange {
    /// Only the copy has it.
    Added,
    /// Only production has it.
    Removed,
    /// It has another type.
    TypeChanged,
}

/// A column that is not the same in a copy and in production.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct ColumnDiff {
    /// Its name.
    pub name: String,
    /// What differs.
    pub change: ColumnChange,
    /// Its Iceberg type in the copy.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub copy_type: Option<serde_json::Value>,
    /// Its Iceberg type in production.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub production_type: Option<serde_json::Value>,
}

/// The rows of a dataset's tables.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct RowCounts {
    /// Those of the copy's table: absent when the copy does not have the dataset.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub copy: Option<u64>,
    /// Those of production's table: absent when production does not have the dataset.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub production: Option<u64>,
}

/// One version of a pipeline's files. It never changes once saved.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct PipelineVersion {
    /// The number as text.
    pub id: String,
    /// The number, from 1.
    pub number: u32,
    /// `saved` for a version that was not deployed, `pending` while its deploy runs, `needs_decision` or `failed` when
    /// the deploy ended without it, `live`, `superseded` by a later one, or `diverged` when the engine has another
    /// version than the one deployed here.
    pub state: String,
    /// The engine's version that this one was deployed as, also while its deploy is not finished; absent when the engine is
    /// not known to have it. The `compared_with` of a plan names the same.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub engine_version: Option<u64>,
    /// What saved it: `console`, `api`, or `rath:<project>@<version>`.
    pub source: String,
    /// Who saved it.
    pub created_by: PipelinePrincipal,
    /// When it was saved, RFC 3339 in UTC.
    pub created_at: String,
    /// Its files, ordered by path: only when one version is read, and only for a caller who may change the pipeline.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub files: Option<Vec<PipelineFile>>,
}

/// Whom a copy of a pipeline is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, utoipa::ToSchema)]
pub enum Isolate {
    /// Its caller: each person has one copy of a pipeline.
    #[serde(rename = "per-user")]
    PerUser,
}

/// The copy to make. It writes to schemas of its own and reads everything that it does not build from production. It
/// needs the right to change the pipeline, because the copy shows its files.
#[derive(Debug, Clone, PartialEq, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CopyPipeline {
    /// Whom it is for.
    pub isolate: Isolate,
    /// The datasets to build, by name; a `+` at the end of one takes everything that reads it too. Without any, and
    /// without `full`, the copy builds what differs from production and everything that reads it.
    #[serde(default)]
    pub select: Vec<String>,
    /// Builds every dataset.
    #[serde(default)]
    pub full: bool,
    /// The percentage of the rows to read from each production table, above 0 and below 100. All of them without it.
    #[serde(default)]
    pub sample: Option<f64>,
}

/// What to deploy, and what happens to the data of the datasets that changed.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct DeployPipeline {
    /// A decision for each dataset that needs one, by its name. The plan of `:validate` lists what each may take.
    #[serde(default)]
    pub decisions: BTreeMap<String, Decision>,
    /// The `fingerprint` of the plan the decisions were made on. The deploy is refused when the pipeline is another one
    /// by now. It is needed with `decisions`.
    #[serde(default)]
    pub fingerprint: Option<String>,
    /// Why, for the audit log: at most 1,024 characters.
    #[serde(default)]
    pub reason: Option<String>,
    /// Deploys over a version that the platform did not make, or for which the engine lost its record.
    #[serde(default)]
    pub accept_diverged: bool,
}

/// What a deploy of the newest version would do.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct PipelinePlan {
    /// The number of the version that was checked.
    pub version: u32,
    /// Names the graph that was checked. Send it with the deploy.
    pub fingerprint: String,
    /// The engine's version that it was compared with; absent before the first deploy.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub compared_with: Option<u64>,
    /// Every dataset.
    pub datasets: Vec<PlannedDataset>,
}

/// One dataset of a plan.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct PlannedDataset {
    /// Its name.
    pub name: String,
    /// What it is.
    pub kind: DatasetKind,
    /// How it differs from the live version.
    pub change: DatasetClass,
    /// Why it counts as changed.
    pub reasons: Vec<String>,
    /// What the engine warns about.
    pub warnings: Vec<String>,
    /// What it reads.
    pub reads: Vec<String>,
    /// Whether it has code of its own, which only the pipeline's owner may deploy.
    pub user_code: bool,
    /// The decisions it may take. Empty when it needs none.
    pub decisions: Vec<Decision>,
    /// Whether `full_refresh` can lose rows: a streaming table gets back only what its sources still hold. The
    /// platform does not know whether they hold everything.
    pub full_refresh_may_lose_data: bool,
}

/// What differs between the newest version and the live one, for someone who may only read the pipeline.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct PipelineChanges {
    /// The number of the newest version.
    pub version: u32,
    /// Whether it was ever checked. Without a check nothing is known about its datasets.
    pub checked: bool,
    /// Whether the check compared it with the version that is live now.
    pub up_to_date: bool,
    /// The changed datasets that the caller may see.
    pub datasets: Vec<ChangedDataset>,
}

/// A dataset that changed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct ChangedDataset {
    /// Its name.
    pub name: String,
}

/// How a job run ended, for a trigger that waits for one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum JobEnd {
    /// Every task succeeded.
    Succeeded,
    /// A task failed.
    Failed,
    /// It was cancelled.
    Cancelled,
    /// It ran longer than it may.
    TimedOut,
}

/// How many of a trigger's tables must have been updated.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum TablesUpdated {
    /// One of them is enough.
    #[default]
    AnyOf,
    /// Each of them since the last run that the trigger started.
    AllOf,
}

fn succeeded() -> Vec<JobEnd> {
    vec![JobEnd::Succeeded]
}

fn least_interval() -> i64 {
    60
}

/// What starts a run of a pipeline besides a person, as a request sets it and the platform stores it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum PipelineTrigger {
    /// Runs at the times of a cron expression.
    Cron {
        /// Five fields, or six with the seconds first.
        expression: String,
        /// The IANA time zone that the expression is read in, such as `Europe/Berlin`.
        time_zone: String,
    },
    /// Runs often enough for the tables to be at most this old.
    TargetLag {
        /// The most that the tables may be behind, in seconds: from 60 to 2,678,400.
        seconds: i64,
    },
    /// Runs when a run of a job of this workspace ends.
    JobFinished {
        /// The job's id or name.
        job: String,
        /// The ends that start the pipeline.
        #[serde(default = "succeeded")]
        states: Vec<JobEnd>,
    },
    /// Runs when tables of the catalog are updated by a commit through it. A table that is registered by its location
    /// is not seen.
    TableUpdated {
        /// From 1 to 100 tables, each as `catalog.schema.table`.
        tables: Vec<String>,
        /// Whether one of them is enough.
        #[serde(default)]
        of: TablesUpdated,
        /// The least time between two runs that this trigger starts, in seconds: from 60.
        #[serde(default = "least_interval")]
        min_interval_seconds: i64,
    },
    /// Runs when a file arrives in a volume.
    FileArrived {
        /// A volume, or a folder in one: `/Volumes/…` or `vol://…`.
        path: String,
        /// What the path of a file under `path` must match: `?`, `*`, `**`. Every file when absent.
        #[serde(default)]
        glob: Option<String>,
        /// The least time between two runs that this trigger starts, in seconds: from 60.
        #[serde(default = "least_interval")]
        min_interval_seconds: i64,
    },
}

impl PipelineTrigger {
    /// The word for it.
    pub(crate) fn kind(&self) -> &'static str {
        match self {
            Self::Cron { .. } => "cron",
            Self::TargetLag { .. } => "target_lag",
            Self::JobFinished { .. } => "job_finished",
            Self::TableUpdated { .. } => "table_updated",
            Self::FileArrived { .. } => "file_arrived",
        }
    }
}

// It has the fields of `PipelineTrigger`, but a type of its own: a request takes only the kinds that this release knows.
/// What starts a run of a pipeline besides a person, in an answer. A later release may answer with a kind that is not
/// here.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CurrentPipelineTrigger {
    /// Runs at the times of a cron expression.
    Cron {
        /// Five fields, or six with the seconds first.
        expression: String,
        /// The IANA time zone that the expression is read in, such as `Europe/Berlin`.
        time_zone: String,
    },
    /// Runs often enough for the tables to be at most this old.
    TargetLag {
        /// The most that the tables may be behind, in seconds: from 60 to 2,678,400.
        seconds: i64,
    },
    /// Runs when a run of a job of this workspace ends.
    JobFinished {
        /// The job's id or name.
        job: String,
        /// The ends that start the pipeline.
        #[serde(default = "succeeded")]
        states: Vec<JobEnd>,
    },
    /// Runs when tables of the catalog are updated by a commit through it. A table that is registered by its location
    /// is not seen.
    TableUpdated {
        /// From 1 to 100 tables, each as `catalog.schema.table`.
        tables: Vec<String>,
        /// Whether one of them is enough.
        #[serde(default)]
        of: TablesUpdated,
        /// The least time between two runs that this trigger starts, in seconds: from 60.
        #[serde(default = "least_interval")]
        min_interval_seconds: i64,
    },
    /// Runs when a file arrives in a volume.
    FileArrived {
        /// A volume, or a folder in one: `/Volumes/…` or `vol://…`.
        path: String,
        /// What the path of a file under `path` must match: `?`, `*`, `**`. Every file when absent.
        #[serde(default)]
        glob: Option<String>,
        /// The least time between two runs that this trigger starts, in seconds: from 60.
        #[serde(default = "least_interval")]
        min_interval_seconds: i64,
    },
}

impl From<PipelineTrigger> for CurrentPipelineTrigger {
    fn from(trigger: PipelineTrigger) -> Self {
        match trigger {
            PipelineTrigger::Cron {
                expression,
                time_zone,
            } => Self::Cron {
                expression,
                time_zone,
            },
            PipelineTrigger::TargetLag { seconds } => Self::TargetLag { seconds },
            PipelineTrigger::JobFinished { job, states } => Self::JobFinished { job, states },
            PipelineTrigger::TableUpdated {
                tables,
                of,
                min_interval_seconds,
            } => Self::TableUpdated {
                tables,
                of,
                min_interval_seconds,
            },
            PipelineTrigger::FileArrived {
                path,
                glob,
                min_interval_seconds,
            } => Self::FileArrived {
                path,
                glob,
                min_interval_seconds,
            },
        }
    }
}

/// Replaces the triggers of a pipeline.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SetPipelineTriggers {
    /// Every trigger that the pipeline has from now on: at most 10, and at most one target lag. Empty for none.
    pub triggers: Vec<PipelineTrigger>,
}

/// The triggers of a pipeline.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct PipelineTriggers {
    /// Each trigger, in the order that they were set.
    pub triggers: Vec<PipelineTriggerState>,
}

/// A trigger and how it does.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct PipelineTriggerState {
    /// The trigger.
    pub trigger: CurrentPipelineTrigger,
    /// When a cron trigger starts a run next. A paused pipeline starts none then.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub next_run_at: Option<String>,
    /// Whether the last runs were short enough for the target lag. Absent before a run of every dataset completed.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub attainable: Option<bool>,
    /// Why it could not start a run the last time that it was due.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub last_error: Option<String>,
}

/// Starts a run.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct RunPipeline {
    /// The datasets to refresh. Empty for every dataset, unless `full_refresh` names some: then only those run.
    #[serde(default)]
    pub datasets: Vec<String>,
    /// Whether the datasets that read the named ones run too.
    #[serde(default)]
    pub include_downstream: bool,
    /// The datasets to empty and fill again from their sources. They run whether `datasets` names them or not.
    #[serde(default)]
    pub full_refresh: Vec<String>,
    /// The streaming tables of `full_refresh`, named again. Such a table is emptied and reads its sources from their
    /// start: rows that a source no longer has are lost. Without its name here the run is refused.
    #[serde(default)]
    pub confirm_data_loss: Vec<String>,
    /// Why. Required with `full_refresh`. At most 1,024 characters.
    #[serde(default)]
    pub reason: Option<String>,
}

/// A run of a pipeline.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct PipelineRun {
    /// Its id, `plu_...`.
    pub id: String,
    /// `queued`, `waiting`, `initializing`, `resolving`, `running`, `completed`, `failed` or `cancelled`. More words
    /// may come.
    pub state: String,
    /// What a run that waits is waiting for: `previous_run`, `compute_unreachable`, `start_unconfirmed`,
    /// `engine_not_ready`, `start_refused`, `start_unanswered`, `deploying` or `dataset_held`. After `start_refused` and
    /// `start_unanswered` the run is not started again: cancel it, and start another. More words may come.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub wait_reason: Option<String>,
    /// Whether it is a run that lasts: a continuous pipeline's run, started again by the platform when it stops.
    pub continuous: bool,
    /// How often the platform started the pipeline again in the last hour. Only for a continuous run that has not
    /// ended.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub restarts_last_hour: Option<u32>,
    /// The compute it was last asked to run on, `cmp_...`. Only for a continuous run that has not ended.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub compute_id: Option<String>,
    /// What started it: `manual`, `cron` or `target_lag`. More words may come.
    pub trigger: String,
    /// Who asked for it.
    pub requested_by: PipelinePrincipal,
    /// Whose rights it read and wrote with, as the engine recorded them. Absent until it started.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub run_as: Option<String>,
    /// The number of the version it runs. Absent until it started.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub version: Option<u32>,
    /// Whether it runs every dataset.
    pub all_datasets: bool,
    /// The datasets it runs: the ones asked for until it starts, every one it runs after. Only those the caller may
    /// see. Empty when it runs all.
    pub datasets: Vec<String>,
    /// Whether the datasets that read the named ones run too.
    pub include_downstream: bool,
    /// The datasets it empties and fills again. Only those the caller may see.
    pub full_refresh: Vec<String>,
    /// Why it was asked for. Absent for a caller who may not change the pipeline.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub reason: Option<String>,
    /// Whether someone asked to stop it.
    pub cancel_requested: bool,
    /// Why it failed.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub error_class: Option<String>,
    /// The error's text, for a caller who may read every source of the pipeline: it can hold values of their rows.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub error_message: Option<String>,
    /// Whether there is a text that the caller may not read.
    pub error_message_withheld: bool,
    /// When it was asked for.
    pub queued_at: String,
    /// When the engine began it.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub started_at: Option<String>,
    /// When it ended.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub ended_at: Option<String>,
    /// What became of each dataset that the caller may see. Only where one run is read.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub refreshes: Option<Vec<DatasetRefresh>>,
    /// What the checks of the datasets that the run committed found. Only where one run is read, and only of datasets
    /// that the caller may see.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub checks: Option<Vec<PipelineCheck>>,
}

/// What a check of a dataset found after a run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct PipelineCheck {
    /// The dataset it is a check of.
    pub dataset: String,
    /// Its name in the files.
    pub name: String,
    /// What a failing row does: `warn`. More words may come.
    pub action: String,
    /// `passed`, `failed`, `not_measured` or `pending`. Only `passed` says that every row holds it.
    pub state: String,
    /// The rows in the table that pass. Only where it was measured.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub passed_rows: Option<i64>,
    /// The rows in the table that fail. Only where it was measured.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub failed_rows: Option<i64>,
    /// Why it was not measured: `cancelled`, `compute_stopped`, `timeout`, `error`, `masked`, `superseded`,
    /// `unavailable` or `interrupted`. More words may come.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub reason: Option<String>,
    /// When it was measured.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub measured_at: Option<String>,
}

/// What a run did with one dataset.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct DatasetRefresh {
    /// The dataset's name.
    pub name: String,
    /// `queued`, `running`, `completed`, `failed`, `skipped`, `cancelled` or `not_selected`. More words may come.
    pub state: String,
    /// How the engine refreshed it, in the engine's words.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub method: Option<String>,
    /// Why it was refreshed that way.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub reason: Option<String>,
    /// Why it failed.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub error_class: Option<String>,
    /// When its new content was committed. A stopped run keeps what it committed.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub committed_at: Option<String>,
}

/// Something that happened in a run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct PipelineEvent {
    /// The run and the number in it: the list's last order field.
    pub id: String,
    /// The run.
    #[schema(value_type = String)]
    pub run: PipelineUpdateId,
    /// Its number in the run, from 1.
    pub seq: i64,
    /// When it happened.
    pub at: String,
    /// What happened, such as `queued`, `started`, `dataset_state` or `ended`. More words may come.
    pub kind: String,
    /// Who says so: `platform` or `engine`.
    pub source: String,
    /// The dataset it is about.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub dataset: Option<String>,
    /// More about it, by its kind.
    #[schema(value_type = std::collections::HashMap<String, serde_json::Value>)]
    pub detail: serde_json::Value,
}

/// The graph of the deployed version.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct PipelineGraph {
    /// The number of the deployed version.
    pub version: u32,
    /// Its datasets.
    pub datasets: Vec<GraphDataset>,
    /// Whether something was left out because the caller may not see it.
    pub hidden: bool,
}

/// One dataset of a graph.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct GraphDataset {
    /// Its name.
    pub name: String,
    /// What it is.
    pub kind: DatasetKind,
    /// What it reads.
    pub reads: Vec<GraphRead>,
}

/// Something that a dataset reads.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct GraphRead {
    /// Its name.
    pub name: String,
    /// Whether it is a dataset of the same pipeline.
    pub dataset: bool,
}

/// What a stop asked for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct StoppedRuns {
    /// The run that has not started and never will.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub cancelled: Option<String>,
    /// The run that is under way. It stops after the dataset it is at; what it committed stays.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub stopping: Option<String>,
}
