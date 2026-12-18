// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! One row of `system.ai.agent_activity`: one tool call through the platform MCP, written when the call ends and never
//! changed after.

use jiff::Timestamp;
use krishiv_platform_types::{PrincipalRef, WorkspaceId};
use serde::{Deserialize, Serialize};

/// What a tool may do.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolClass {
    /// Reads.
    Read,
    /// Starts or stops work.
    Run,
    /// Files a proposal; never changes anything itself.
    Write,
}

/// How a call ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    /// It answered.
    Ok,
    /// A rule refused it.
    Refused,
    /// It failed.
    Error,
    /// It filed a proposal.
    Proposed,
}

/// Which kind of rule refused a call.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReasonClass {
    /// A limit of the agent or the workspace.
    Limit,
    /// The tool's class.
    Class,
    /// A missing right.
    Grant,
    /// `mcp_enabled` or `mcp_data_tools`.
    Switch,
}

/// One row. The fields are the table's columns; `event_date` is the day of `event_time` in UTC.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AgentActivity {
    /// Unique.
    pub call_id: String,
    /// When the call ended.
    pub event_time: Timestamp,
    /// The workspace.
    pub workspace_id: WorkspaceId,
    /// Who called: from the verified token, never from the call.
    pub principal: PrincipalRef,
    /// The SHA-256 of the MCP session id, never the id; `None` for a call without a session.
    pub conversation_id: Option<String>,
    /// The trace the caller stated, so the calls of one turn can be read together.
    pub trace_id: Option<String>,
    /// `platform_mcp`.
    pub surface: String,
    /// The tool.
    pub tool: String,
    /// Its class.
    pub tool_class: ToolClass,
    /// The vocabulary the tool was served from.
    pub vocabulary_version: String,
    /// The arguments, at most 4 KiB: SQL without its literals, a field marked as content as its size and hash.
    pub inputs_redacted: String,
    /// On a row that counts refusals, how many.
    pub refusal_count: Option<u64>,
    /// Joins `system.query.history`.
    pub query_id: Option<String>,
    /// Rows answered.
    pub rows_returned: Option<u64>,
    /// Bytes answered.
    pub bytes_returned: Option<u64>,
    /// How it ended.
    pub outcome: Outcome,
    /// What refused it.
    pub reason_class: Option<ReasonClass>,
    /// The proposal a `write` call filed.
    pub proposal_id: Option<String>,
    /// From the request to the answer.
    pub latency_ms: u64,
    /// The request's id, shared with the logs and the audit record.
    pub support_id: String,
}

/// What refused calls share one row by: the same workspace, principal, tool and reason in the
/// same minute.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RefusalKey {
    /// The workspace: a row belongs to one.
    pub workspace: WorkspaceId,
    /// The principal's id.
    pub principal: String,
    /// The tool.
    pub tool: String,
    /// What refused it.
    pub reason: ReasonClass,
    /// Minutes since the epoch, rounded down.
    pub minute: i64,
}

impl RefusalKey {
    /// The key of a refusal at `at`.
    #[must_use]
    pub fn new(
        workspace: WorkspaceId,
        principal: &str,
        tool: &str,
        reason: ReasonClass,
        at: Timestamp,
    ) -> Self {
        Self {
            workspace,
            principal: principal.to_owned(),
            tool: tool.to_owned(),
            reason,
            minute: at.as_second().div_euclid(60),
        }
    }
}

#[cfg(test)]
mod tests {
    use krishiv_platform_types::PlatformId;

    use super::*;

    #[test]
    fn refusals_of_one_minute_share_a_row() {
        let at = |s| Timestamp::from_second(s).unwrap_or(Timestamp::UNIX_EPOCH);
        let ws = |n| WorkspaceId::from_uuid(uuid::Uuid::from_u128(n));
        let key = |s| RefusalKey::new(ws(1), "sp_a", "run_query", ReasonClass::Limit, at(s));
        assert_ne!(
            key(120),
            RefusalKey::new(ws(2), "sp_a", "run_query", ReasonClass::Limit, at(120))
        );
        assert_eq!(key(120), key(179));
        assert_ne!(key(179), key(180));
        assert_ne!(
            key(120),
            RefusalKey::new(ws(1), "sp_a", "run_query", ReasonClass::Grant, at(120))
        );
        assert_ne!(
            key(120),
            RefusalKey::new(ws(1), "sp_b", "run_query", ReasonClass::Limit, at(120))
        );
    }
}
