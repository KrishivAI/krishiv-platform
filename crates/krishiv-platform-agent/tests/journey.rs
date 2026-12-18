// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The journey "an agent as a user", one test per step. Each is ignored until its step lands; from then on it runs
//! against the test Postgres and a real engine.

#[test]
#[ignore = "an organization admin creates an agent with an owner and a purpose; anyone else is refused"]
fn step_1_create_an_agent() -> Result<(), &'static str> {
    Err("not built yet")
}

#[test]
#[ignore = "the owner makes a credential, sees its secret once and exchanges it for a token of one audience; a third live credential is refused"]
fn step_2_credential_and_token() -> Result<(), &'static str> {
    Err("not built yet")
}

#[test]
#[ignore = "a workspace admin admits the agent as viewer; MANAGE, WRITE, a team and an admin role are refused"]
fn step_3_admit_as_viewer() -> Result<(), &'static str> {
    Err("not built yet")
}

#[test]
#[ignore = "a compute refuses to open the agent's session, beside the check of RUN, until its group document holds the agent's limits"]
fn step_4_limits_reach_the_compute() -> Result<(), &'static str> {
    Err("not built yet")
}

#[test]
#[ignore = "a query past the scan, row, byte or time limit is refused and names the limit, its value and who can raise it"]
fn step_5_a_limit_refuses_by_name() -> Result<(), &'static str> {
    Err("not built yet")
}

#[test]
#[ignore = "the agent lists only the computes and jobs it may use; trigger_run needs RUN on the job and allow_trigger_run"]
fn step_6_platform_tools() -> Result<(), &'static str> {
    Err("not built yet")
}

#[test]
#[ignore = "get_table_context, search_terms and list_verified_queries answer published items whose tables the agent may all see"]
fn step_7_context_tools() -> Result<(), &'static str> {
    Err("not built yet")
}

#[test]
#[ignore = "propose_change files a proposal and changes nothing; its principal and object never come from the call"]
fn step_8_propose() -> Result<(), &'static str> {
    Err("not built yet")
}

#[test]
#[ignore = "two people accept at once: one applies, as that person, the other is told its state"]
fn step_9_accept_once() -> Result<(), &'static str> {
    Err("not built yet")
}

#[test]
#[ignore = "an applier that dies while applying: the lease moves and the change is applied once"]
fn step_10_applier_dies() -> Result<(), &'static str> {
    Err("not built yet")
}

#[test]
#[ignore = "every call is one activity row, also across a restart; refusals of one minute share a row; no row holds a literal or a secret"]
fn step_11_activity_rows() -> Result<(), &'static str> {
    Err("not built yet")
}

#[test]
#[ignore = "suspend ends the agent's MCP access at once, its sessions within one sweep, and its queries; resume restores sign-in only"]
fn step_12_suspend() -> Result<(), &'static str> {
    Err("not built yet")
}

#[test]
#[ignore = "deactivating a person suspends their agents in the same transaction; reactivating them resumes none"]
fn step_13_owner_leaves() -> Result<(), &'static str> {
    Err("not built yet")
}

#[test]
#[ignore = "krishiv agent, krishiv mcp config and krishiv approvals do all of this from a terminal"]
fn step_14_cli() -> Result<(), &'static str> {
    Err("not built yet")
}

#[test]
#[ignore = "a second workspace and a second organization see no agent, limit, proposal, context item or activity row of the first"]
fn step_15_isolation() -> Result<(), &'static str> {
    Err("not built yet")
}
