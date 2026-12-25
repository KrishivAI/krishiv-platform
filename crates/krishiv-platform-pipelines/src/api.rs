// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The bodies of the pipelines API.

use serde::{Deserialize, Serialize};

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
    /// The version of this record, for `If-Match`. It is not the version of the files.
    pub version: u64,
}

/// One version of a pipeline's files. It never changes once saved.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct PipelineVersion {
    /// The number as text.
    pub id: String,
    /// The number, from 1.
    pub number: u32,
    /// `saved` for a version that was not deployed.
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
