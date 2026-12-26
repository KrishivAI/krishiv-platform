// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The rows of `system.ai.agent_activity` (AM-T8): the platform MCP's spool delivers them here in batches. A row is
//! written once; a batch delivered again (the answer was lost, or the process restarted) changes nothing.

use serde_json::Value;
use uuid::Uuid;

use crate::{StoreError, TenantTx};

/// Writes `rows`, a JSON array with one object per row in the shape `krishiv_platform_agent::activity::AgentActivity`
/// serializes to, into the workspace of `tx` and answers how many were new. The organization and workspace are the
/// caller's, never the rows': a `workspace_id` in an object is not read.
///
/// # Errors
/// [`StoreError::Database`] when a row breaks a constraint or has no day partition, or the database cannot be
/// reached: no row of the batch is then written.
pub async fn write_activity(
    tx: &mut TenantTx,
    org_id: Uuid,
    workspace_id: Uuid,
    rows: &Value,
) -> Result<u64, StoreError> {
    let done = sqlx::query!(
        r#"INSERT INTO agent_activity (
               org_id, workspace_id, event_time, call_id, principal_id, principal_name, principal_kind,
               conversation_id, trace_id, surface, tool, tool_class, vocabulary_version, inputs_redacted,
               refusal_count, query_id, rows_returned, bytes_returned, outcome, reason_class, proposal_id,
               latency_ms, support_id)
           SELECT $1, $2, r.event_time, r.call_id, r.principal ->> 'id', r.principal ->> 'name',
                  CASE r.principal ->> 'kind' WHEN 'service_principal' THEN 'service'
                       ELSE r.principal ->> 'kind' END,
                  r.conversation_id, r.trace_id, r.surface, r.tool, r.tool_class, r.vocabulary_version,
                  r.inputs_redacted, r.refusal_count, r.query_id, r.rows_returned, r.bytes_returned, r.outcome,
                  r.reason_class, r.proposal_id, r.latency_ms, r.support_id
           FROM jsonb_to_recordset($3::jsonb) AS r(
               event_time timestamptz, call_id text, principal jsonb, conversation_id text, trace_id text,
               surface text, tool text, tool_class text, vocabulary_version text, inputs_redacted text,
               refusal_count bigint, query_id text, rows_returned bigint, bytes_returned bigint, outcome text,
               reason_class text, proposal_id text, latency_ms bigint, support_id text)
           ON CONFLICT (org_id, workspace_id, event_time, call_id) DO NOTHING"#,
        org_id,
        workspace_id,
        rows,
    )
    .execute(&mut **tx)
    .await?;
    Ok(done.rows_affected())
}
