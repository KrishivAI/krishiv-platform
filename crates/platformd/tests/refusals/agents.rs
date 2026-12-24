// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Agents, their credentials and the workspaces they are admitted to.

use krishiv_platform_types::{PersonId, PlatformId as _, ProposalId, WorkspaceId};
use serde_json::{Value, json};

use crate::{Area, TestResult, World};

pub(crate) const AREA: Area = Area {
    answers: ANSWERS,
    empty: &[],
    query: |_, _| None,
    body,
};

/// See [`Area::answers`].
const ANSWERS: &[(&str, [u16; 4])] = &[
    ("admit_agent", [403, 403, 404, 201]),
    ("create_agent", [403, 403, 403, 201]),
    ("create_agent_credential", [404, 404, 404, 201]),
    ("delete_agent", [403, 403, 403, 412]),
    ("delete_agent_credential", [404, 404, 404, 204]),
    ("get_agent", [404, 404, 404, 200]),
    ("get_agent_limits", [404, 404, 404, 200]),
    ("get_agent_settings", [403, 403, 404, 200]),
    ("get_proposal", [404, 404, 404, 200]),
    ("list_agent_credentials", [404, 404, 404, 200]),
    ("list_agents", [200, 200, 200, 200]),
    ("list_proposals", [200, 200, 404, 200]),
    ("accept_proposal", [403, 403, 404, 200]),
    ("reject_proposal", [403, 403, 404, 200]),
    ("withdraw_proposal", [404, 404, 404, 200]),
    ("list_workspace_agents", [200, 200, 404, 200]),
    ("remove_agent", [403, 403, 404, 204]),
    ("resume_agent", [404, 404, 404, 200]),
    ("suspend_agent", [404, 404, 404, 200]),
    ("transfer_agent", [403, 403, 403, 200]),
    ("update_agent", [404, 404, 404, 412]),
    ("update_agent_limits", [403, 403, 404, 412]),
    ("update_agent_settings", [403, 403, 404, 412]),
];

/// Makes what the paths of this area name.
pub(crate) async fn fill(w: &mut World, boss: &str) -> TestResult {
    let admin = PersonId::from_uuid(w.admin).to_string();
    let made = w
        .make(
            boss,
            "/org/agents",
            json!({"name": "walker", "owner": {"kind": "person", "id": admin}, "purpose": "Walk"}),
        )
        .await?;
    let agent = made["id"].as_str().ok_or("no id")?.to_owned();
    w.name("agent", &agent);
    let made = w
        .make(boss, &format!("/org/agents/{agent}/credentials"), json!({}))
        .await?;
    w.name(
        "delete_agent_credential.credential",
        made["id"].as_str().ok_or_else(|| made.to_string())?,
    );
    // The admin's own proposals, one for each call that ends one: nobody else sees them, as they are not ones
    // that need `manage` on the workspace.
    for key in [
        "proposal",
        "accept_proposal.proposal",
        "reject_proposal.proposal",
        "withdraw_proposal.proposal",
    ] {
        let ws = WorkspaceId::from_uuid(w.ws);
        let proposal = w
            .plant(&format!(
                "INSERT INTO proposals (org_id, workspace_id, id, kind, proposer_id, proposer_name, source, \
                 summary, target, object_type, object_id, verb, payload, payload_sha256, payload_bytes, \
                 expires_at) \
                 VALUES ($1, $2, gen_random_uuid(), 'api', $3, 'Asha Rao', 'mcp', '{key}', 'start_compute', \
                 'workspace', '{ws}', 'use', '{{}}', decode(repeat('00', 32), 'hex'), 2, \
                 now() + interval '1 day') RETURNING id"
            ))
            .await?;
        w.name(key, ProposalId::from_uuid(proposal));
    }
    Ok(())
}

/// See [`Area::body`].
fn body(w: &World, operation: &str) -> Option<Value> {
    let person = &w.named["person"];
    Some(match operation {
        "create_agent" => json!({
            "name": "second", "owner": {"kind": "person", "id": person}, "purpose": "Walk",
        }),
        "update_agent" => json!({"purpose": "Changed"}),
        "update_agent_limits" => json!({"limits": {}}),
        "update_agent_settings" => json!({
            "mcp_enabled": true, "mcp_data_tools": "on", "approval_expiry_seconds": 3600, "defaults": {},
        }),
        "transfer_agent" => {
            json!({"owner": {"kind": "person", "id": PersonId::from_uuid(w.admin).to_string()}})
        }
        "create_agent_credential" | "suspend_agent" => json!({}),
        "admit_agent" => json!({"agent": w.named["agent"]}),
        _ => return None,
    })
}
