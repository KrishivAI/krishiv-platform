// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What the routes answer. Nothing of the backend is in it: no container, address or key.

use serde::Serialize;
use utoipa::ToSchema;

/// One page of a workspace's sandboxes.
#[derive(Debug, Clone, PartialEq, Serialize, ToSchema)]
pub struct SandboxList {
    /// The sandboxes, newest first.
    pub items: Vec<Sandbox>,
    /// The token of the next page; null on the last one.
    pub next_page_token: Option<String>,
}

/// One sandbox: an isolated place where a person's code runs.
#[derive(Debug, Clone, PartialEq, Serialize, ToSchema)]
pub struct Sandbox {
    /// Its id, `sbx_…`.
    pub id: String,
    /// `session` (a notebook's kernels) or `task` (one attempt of a run's task).
    pub profile: String,
    /// Whose rights its code has.
    pub owner: SandboxPrincipal,
    /// What it was made for.
    pub requested_by: SandboxFor,
    /// The compute its engine client reaches; null when it has none.
    pub compute_id: Option<String>,
    /// `requested`, `starting`, `running`, `stopping`, `destroyed`, `refused` or `failed`.
    pub state: String,
    /// Since when it is in that state, RFC 3339.
    pub state_since: String,
    /// Why it was stopped: `idle`, `lifetime`, `deadline`, `lease`, `owner`, `admin` or `backend_lost`; null when
    /// nothing stopped it.
    pub stop_reason: Option<String>,
    /// What went wrong; null when nothing did.
    pub problem: Option<SandboxTrouble>,
    /// How its code ended; null while that is not known.
    pub end: Option<SandboxEnd>,
    /// Its share of processors, in thousandths of one.
    pub cpu_millis: i64,
    /// The memory it may use, in bytes.
    pub memory_bytes: i64,
    /// The disk it may fill, in bytes.
    pub disk_bytes: i64,
    /// When its code last did something, RFC 3339; null before it runs.
    pub last_activity_at: Option<String>,
    /// When it was asked for, RFC 3339.
    pub created_at: String,
    /// When it was gone, RFC 3339; null before that.
    pub finished_at: Option<String>,
}

/// Whose rights a sandbox's code has.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct SandboxPrincipal {
    /// `person` or `service_principal`.
    pub kind: String,
    /// Its id, `usr_…` or `sp_…`.
    pub id: String,
    /// Its name; null when it was removed.
    pub name: Option<String>,
}

/// What a sandbox was made for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct SandboxFor {
    /// `notebook`, `run` or `git_operation`.
    pub kind: String,
    /// A notebook's session.
    pub session_id: Option<String>,
    /// A run's job.
    pub job_id: Option<String>,
    /// The run.
    pub run_id: Option<String>,
    /// The key of the run's task in its job.
    pub task: Option<String>,
    /// The run's repair pass, 0 for the run itself.
    pub repair_pass: Option<i64>,
    /// The attempt in the pass, from 1.
    pub attempt: Option<i64>,
}

/// What went wrong with a sandbox.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct SandboxTrouble {
    /// The problem's stable class, `KRISHIV_SANDBOX_…`.
    pub class: String,
    /// The problem in words.
    pub message: String,
}

/// How a sandbox's code ended.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct SandboxEnd {
    /// The kind of end: `exited` and `signalled` have a value.
    pub kind: String,
    /// The exit code or the signal's number.
    pub value: Option<i32>,
}
