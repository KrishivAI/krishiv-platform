// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI

//! Agents, their credentials and the workspaces that admit them.

use krishiv_platform_types::{PersonId, PlatformId as _, TeamId};
use serde_json::{Value, json};
use uuid::Uuid;

use super::{Area, Run, TestResult, leaves_its_records, stale, text, to, with};

pub(crate) const AREA: Area = Area {
    name: "agents",
    operations: &OPERATIONS,
    without_allowed: &[],
    without_failed: &WITHOUT_FAILED,
    elsewhere: &[],
};

#[test]
fn each_operation_leaves_its_records() -> TestResult {
    leaves_its_records(&AREA, walk)
}

/// The served operations of the area that record and need a caller, by name.
const OPERATIONS: [&str; 12] = [
    "admit_agent",
    "create_agent",
    "create_agent_credential",
    "delete_agent",
    "delete_agent_credential",
    "remove_agent",
    "resume_agent",
    "suspend_agent",
    "transfer_agent",
    "update_agent",
    "update_agent_limits",
    "update_agent_settings",
];

/// No failing call here, and why.
const WITHOUT_FAILED: [&str; 3] = [
    // `404` for an agent that is not there; else only an error of ours.
    "admit_agent",
    // `404` for a credential that is not there; else only an error of ours.
    "delete_agent_credential",
    // As `admit_agent`.
    "remove_agent",
];

/// An agent from its making to its end.
async fn walk(run: &mut Run<'_>) -> TestResult {
    let owner = json!({"kind": "person", "id": PersonId::from_uuid(run.w.person).to_string()});
    let reporter = json!({"name": "reporter", "owner": owner, "purpose": "Weekly numbers"});
    let agent = run.made("create_agent", with("", reporter.clone())).await?;
    let agent = text(&agent, "id")?;
    run.fails("create_agent", with("", reporter)).await?;
    run.made(
        "update_agent",
        with(&agent, json!({"purpose": "Daily numbers"})),
    )
    .await?;
    run.fails("update_agent", stale(&agent, json!({"purpose": "None"})))
        .await?;
    let credential = run
        .made("create_agent_credential", with(&agent, json!({})))
        .await?;
    let late = json!({"expires_at": "2001-01-01T00:00:00Z"});
    run.fails("create_agent_credential", with(&agent, late))
        .await?;
    let credential = text(&credential, "id")?;
    run.made(
        "delete_agent_credential",
        to(&format!("{agent}/{credential}")),
    )
    .await?;
    run.made("admit_agent", with("", json!({"agent": agent})))
        .await?;
    let limits = json!({"limits": {"max_concurrent": 2}});
    run.made("update_agent_limits", with(&agent, limits))
        .await?;
    let limits = json!({"limits": {}});
    run.fails("update_agent_limits", stale(&agent, limits))
        .await?;
    let settings = json!({
        "mcp_enabled": false, "mcp_data_tools": "on", "approval_expiry_seconds": 3600, "defaults": {},
    });
    run.made("update_agent_settings", with("", settings.clone()))
        .await?;
    run.fails("update_agent_settings", stale("", settings))
        .await?;
    run.made("remove_agent", to(&agent)).await?;
    let why = json!({"reason": "It asks too much"});
    run.made("suspend_agent", with(&agent, why)).await?;
    run.made("resume_agent", to(&agent)).await?;
    let too_long = json!({"reason": "x".repeat(501)});
    run.fails("suspend_agent", with(&agent, too_long)).await?;
    let team = Uuid::now_v7();
    let mut admin = run.w.db.connect_admin().await?;
    sqlx::query(
        "INSERT INTO principals (org_id, id, kind, name, name_key) VALUES ($1, $2, 'team', 'Agent owners', 'agent owners')",
    )
    .bind(run.w.org)
    .bind(team)
    .execute(&mut admin)
    .await?;
    let to_team = json!({"owner": {"kind": "team", "id": TeamId::from_uuid(team).to_string()}});
    run.made("transfer_agent", with(&agent, to_team)).await?;
    // No person has the team's id.
    let nobody = json!({"owner": {"kind": "person", "id": PersonId::from_uuid(team).to_string()}});
    run.fails("transfer_agent", with(&agent, nobody)).await?;
    // The team has no members, so nobody answers for the agent.
    run.made("suspend_agent", with(&agent, json!({}))).await?;
    run.fails("resume_agent", to(&agent)).await?;
    run.fails("delete_agent", stale(&agent, Value::Null))
        .await?;
    run.made("delete_agent", to(&agent)).await?;
    Ok(())
}
