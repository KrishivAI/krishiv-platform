// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The bodies of the pipelines API.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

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
    /// The number of its newest saved version.
    pub current_version: u32,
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
