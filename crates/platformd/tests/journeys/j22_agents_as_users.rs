// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! J22 Agents as users: an agent is a user of the platform with its own identity, limits and context tools, over MCP; no SQL data tools in 0.2. Checkpoint: Sat 01-16.

use super::common::{Step, pending};

#[test]
#[ignore = "AG-1 (with ID-1)"]
fn s01_an_agent_gets_a_token_and_lists_tools() -> Step {
    pending(
        "AG-1",
        "an agent identity gets a token; the MCP endpoint accepts it and lists its tools",
    )
}

#[test]
#[ignore = "AG-1"]
fn s02_the_agent_reads_context_through_the_tools() -> Step {
    pending(
        "AG-1",
        "the agent reads the catalog's context (tables, columns, comments) through the context tools",
    )
}

#[test]
#[ignore = "AG-1"]
fn s03_a_tool_outside_the_role_is_refused() -> Step {
    pending(
        "AG-1",
        "a tool call outside the agent's role is refused with the documented error",
    )
}

#[test]
#[ignore = "AG-1"]
fn s04_the_rate_limit_refuses_past_it() -> Step {
    pending(
        "AG-1",
        "the agent's rate limit refuses the call past it and names the limit",
    )
}

#[test]
#[ignore = "AG-1"]
fn s05_the_budget_limit_stops_calls() -> Step {
    pending(
        "AG-1",
        "the agent's budget limit stops further calls and says so",
    )
}

#[test]
#[ignore = "AG-1"]
fn s06_calls_are_audited_as_the_agent() -> Step {
    pending(
        "AG-1",
        "every tool call is in the audit log with the agent as actor and the person who owns it",
    )
}

#[test]
#[ignore = "AG-1"]
fn s07_revoking_the_token_stops_the_agent() -> Step {
    pending("AG-1", "revoking the agent's token stops its next call")
}

#[test]
#[ignore = "RT-1"]
fn s08_a_statement_is_attributed_to_the_agent() -> Step {
    pending(
        "RT-1",
        "a statement the agent sends with its token to the statements API is attributed to it in the query history",
    )
}

#[test]
#[ignore = "AG-1"]
fn s09_the_console_lists_the_agents() -> Step {
    pending(
        "AG-1",
        "the console lists the agents with their limits and last call",
    )
}

#[test]
#[ignore = "AG-1"]
fn s10_no_access_is_not_found() -> Step {
    pending("AG-1", "a person without access to an agent gets not found")
}
