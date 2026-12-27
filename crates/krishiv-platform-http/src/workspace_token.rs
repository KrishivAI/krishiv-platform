// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The claims of the signed tokens of the workspace audience: what a compute's
//! engine trusts for minutes without asking the control plane. The compute-internal audience is
//! [`crate::internal`]'s.
//!
//! | Claim | Compute token | Statement token | `session` sandbox | `task` sandbox |
//! |---|---|---|---|---|
//! | `aud` | the workspace's | the compute's | the workspace's | the workspace's |
//! | `sub`, `org_id`, `workspace_id`, `role` | yes | yes | yes | yes |
//! | `compute_id` | no: good at every compute | yes | yes | yes |
//! | `kind` `sandbox`, `profile`, `sandbox_id` | no | no | yes | yes |
//! | `job` | no | no | no | yes |
//!
//! A Git operation's sandbox holds no workspace token: it runs on no compute, and the Git module's own routes are all
//! it calls.
//!
//! The table holds by construction: the fields are private, each kind has one constructor, and only
//! [`WorkspaceClaims::sandbox`] sets a sandbox's claims, so a verifier may read "`kind` is there" as "this is a
//! sandbox's identity". `iss`, `iat`, `exp` and `jti` are the signer's to add. No token carries the role `operator`,
//! a grant or a secret.
//!
//! `sub` is the principal's id as bare UUID text, what the statement path sends as `x-krishiv-act-as-user`: the
//! engine knows a person by that text, so a second form would make two people of one.

use krishiv_platform_types::{ComputeId, PlatformId as _, WorkspaceId};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::internal::Profile;

/// The role of every minted token.
pub const ROLE_USER: &str = "user";
/// The `kind` of a sandbox's identity token.
pub const KIND_SANDBOX: &str = "sandbox";

/// The audience of every compute of a workspace: `krishiv:ws:<workspace id>` and nothing after it. An engine compares
/// the whole text; the gateway and MCP, which are other surfaces, have audiences with a suffix.
#[must_use]
pub fn workspace_audience(workspace: WorkspaceId) -> String {
    format!("krishiv:ws:{workspace}")
}

/// The name `compute` of `workspace` has at its engine (`krishiv.compute.id`): `<workspace>/<compute>`. The engine
/// writes it in every query event, and one that checks statement tokens takes [`compute_audience`]'s text from it.
#[must_use]
pub fn compute_name(workspace: WorkspaceId, compute: ComputeId) -> String {
    format!("{workspace}/{compute}")
}

/// The audience of the statement token for `compute` of `workspace`: `krishiv:cmp:<workspace>/<compute>`. Never
/// the workspace's, so an engine that checks no compute claim refuses the token instead of taking it at every
/// compute of the workspace.
#[must_use]
pub fn compute_audience(workspace: WorkspaceId, compute: ComputeId) -> String {
    format!("krishiv:cmp:{}", compute_name(workspace, compute))
}

/// Whether `audience` is the statement audience of `compute` of `workspace`: compared whole, never by prefix.
#[must_use]
pub fn is_compute_audience(audience: &str, workspace: WorkspaceId, compute: ComputeId) -> bool {
    audience == compute_audience(workspace, compute)
}

/// Whose rights a token carries, and where.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Subject {
    /// The organization.
    pub org_id: Uuid,
    /// The workspace.
    pub workspace_id: WorkspaceId,
    /// The principal.
    pub principal_id: Uuid,
}

/// The attempt of a job's task a `task` sandbox runs (the attempt's key). A reader ignores a field it does not know:
/// the next release may add one, and the two run side by side during an upgrade.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobAttempt {
    /// The job.
    pub job_id: Uuid,
    /// The run.
    pub job_run_id: Uuid,
    /// The task's key in the job's definition.
    pub task_key: String,
    /// The repair pass, 0 for the run itself.
    pub task_repair_pass: u32,
    /// The attempt within the pass.
    pub task_attempt: u32,
}

/// What runs in a sandbox that holds a workspace token. The sandbox manager is the only maker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SandboxRun {
    /// A notebook kernel, as the person it belongs to.
    Session,
    /// A job's attempt, as the job's `run_as` principal.
    Task(JobAttempt),
}

/// The kind-specific claims (see the module doc).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WorkspaceClaims {
    aud: String,
    sub: String,
    org_id: Uuid,
    workspace_id: Uuid,
    role: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    compute_id: Option<Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    kind: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    profile: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    sandbox_id: Option<Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    job: Option<JobAttempt>,
}

impl WorkspaceClaims {
    /// A compute token: SQL, BI and local development, at any compute of the workspace.
    #[must_use]
    pub fn compute(subject: Subject) -> Self {
        Self {
            aud: workspace_audience(subject.workspace_id),
            sub: subject.principal_id.to_string(),
            org_id: subject.org_id,
            workspace_id: subject.workspace_id.as_uuid(),
            role: ROLE_USER,
            compute_id: None,
            kind: None,
            profile: None,
            sandbox_id: None,
            job: None,
        }
    }

    /// The page's statement token, for one compute: that compute's own audience and its claim.
    #[must_use]
    pub fn statement(subject: Subject, compute: ComputeId) -> Self {
        Self {
            aud: compute_audience(subject.workspace_id, compute),
            compute_id: Some(compute.as_uuid()),
            ..Self::compute(subject)
        }
    }

    /// The identity token of the sandbox `sandbox_id`, for one compute.
    #[must_use]
    pub fn sandbox(subject: Subject, compute_id: Uuid, sandbox_id: Uuid, run: SandboxRun) -> Self {
        let (profile, job) = match run {
            SandboxRun::Session => (Profile::Session, None),
            SandboxRun::Task(job) => (Profile::Task, Some(job)),
        };
        Self {
            kind: Some(KIND_SANDBOX),
            profile: Some(profile.as_str()),
            sandbox_id: Some(sandbox_id),
            job,
            compute_id: Some(compute_id),
            ..Self::compute(subject)
        }
    }
}

#[cfg(test)]
mod tests {
    use std::error::Error;

    use serde_json::{Value, json};

    use super::*;

    const ORG: Uuid = Uuid::from_u128(1);
    const WS: Uuid = Uuid::from_u128(2);
    const WHO: Uuid = Uuid::from_u128(3);
    const COMPUTE: Uuid = Uuid::from_u128(4);
    const SANDBOX: Uuid = Uuid::from_u128(5);

    fn subject() -> Subject {
        Subject {
            org_id: ORG,
            workspace_id: WorkspaceId::from_uuid(WS),
            principal_id: WHO,
        }
    }

    fn attempt() -> JobAttempt {
        JobAttempt {
            job_id: Uuid::from_u128(6),
            job_run_id: Uuid::from_u128(7),
            task_key: "load".to_owned(),
            task_repair_pass: 1,
            task_attempt: 2,
        }
    }

    /// The text an engine is configured with: a literal, so that a change of the id's form fails here.
    const AUDIENCE: &str = "krishiv:ws:ws_00000000000000000000000002";

    /// The claims every kind has; each test adds its own and compares the whole object, so a claim too many fails.
    fn base() -> Value {
        json!({
            "aud": AUDIENCE,
            "sub": WHO.to_string(),
            "org_id": ORG,
            "workspace_id": WS,
            "role": "user",
        })
    }

    fn with(extra: Value) -> Value {
        let mut claims = base();
        if let (Value::Object(to), Value::Object(from)) = (&mut claims, extra) {
            to.extend(from);
        }
        claims
    }

    #[test]
    fn an_attempt_with_a_field_of_a_later_release_is_read() -> Result<(), Box<dyn Error>> {
        let mut text = serde_json::to_value(attempt())?;
        text["added_later"] = json!(1);
        assert_eq!(serde_json::from_value::<JobAttempt>(text)?, attempt());
        Ok(())
    }

    fn want_aud(claims: &Value) -> &str {
        claims["aud"].as_str().unwrap_or_default()
    }

    #[test]
    fn a_compute_token_names_no_compute() -> Result<(), Box<dyn Error>> {
        let claims = serde_json::to_value(WorkspaceClaims::compute(subject()))?;
        assert_eq!(claims, base());
        Ok(())
    }

    #[test]
    fn a_statement_token_names_its_compute_and_no_sandbox() -> Result<(), Box<dyn Error>> {
        let compute = ComputeId::from_uuid(COMPUTE);
        let claims = serde_json::to_value(WorkspaceClaims::statement(subject(), compute))?;
        let want = json!({
            "aud": "krishiv:cmp:ws_00000000000000000000000002/cmp_00000000000000000000000004",
            "compute_id": COMPUTE,
        });
        assert_eq!(claims, with(want));
        assert!(is_compute_audience(
            want_aud(&claims),
            WorkspaceId::from_uuid(WS),
            compute
        ));
        assert!(!is_compute_audience(
            AUDIENCE,
            WorkspaceId::from_uuid(WS),
            compute
        ));
        Ok(())
    }

    #[test]
    fn a_kernel_token_says_it_is_a_session_sandbox() -> Result<(), Box<dyn Error>> {
        let claims = serde_json::to_value(WorkspaceClaims::sandbox(
            subject(),
            COMPUTE,
            SANDBOX,
            SandboxRun::Session,
        ))?;
        let want = json!({
            "compute_id": COMPUTE, "kind": "sandbox", "profile": "session", "sandbox_id": SANDBOX,
        });
        assert_eq!(claims, with(want));
        Ok(())
    }

    #[test]
    fn a_run_token_carries_its_attempt() -> Result<(), Box<dyn Error>> {
        let run = SandboxRun::Task(attempt());
        let claims =
            serde_json::to_value(WorkspaceClaims::sandbox(subject(), COMPUTE, SANDBOX, run))?;
        let want = json!({
            "compute_id": COMPUTE, "kind": "sandbox", "profile": "task", "sandbox_id": SANDBOX,
            "job": {
                "job_id": Uuid::from_u128(6), "job_run_id": Uuid::from_u128(7), "task_key": "load",
                "task_repair_pass": 1, "task_attempt": 2,
            },
        });
        assert_eq!(claims, with(want));
        Ok(())
    }
}
