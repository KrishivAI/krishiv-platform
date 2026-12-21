---
description: "Limits on agents in the Krishiv Platform: queries, memory, scans, results, tool calls and sessions, where they are set and what a refusal says."
---

# Limits

> **Draft.** Three limits hold in this release: the caps of one `run_query` ([Tools](tools.md)), the open MCP sessions
> of one replica, and how many `run_query` calls one person has running at once in a workspace, which is 4.
> Everything else on this page is the design, and none of the numbers can be set yet.

Each agent has limits in each workspace it is admitted to. A workspace admin sets the workspace's defaults and
can set other numbers for one agent, higher or lower; an empty value means the workspace default. A default holds
for each agent on its own, not for all agents together.

| Limit | Name | Default |
|---|---|---|
| Queries at once | `max_concurrent` | Workspace default |
| Queries waiting | `max_queued` | Workspace default |
| Memory for one query | `per_query_memory_bytes` | Workspace default |
| Memory for all the agent's queries | `agent_memory_bytes` | Workspace default |
| Bytes scanned per period | `scan_budget_bytes`, `scan_budget_period` | Workspace default |
| Rows and bytes returned by a tool | `max_result_rows`, `max_result_bytes` | Workspace default |
| Tool calls per minute | `tool_calls_per_minute` | Workspace default |
| Open MCP sessions | `max_sessions` | 2 |
| Seconds one query may run | `max_query_seconds` | Workspace default, 600 until an admin sets another |
| May start and cancel job runs | `allow_trigger_run` | `false` |
| Compute its tools use | `default_compute_id` | The workspace's default MCP compute |

People who use the platform MCP have limits too: `person_tool_calls_per_minute` (120) and
`person_max_sessions` (4), set per workspace.

Limits on queries and memory hold on each compute, not across them. Until the engine runs agents below people,
an agent's queries run in a group of their own at normal priority.

Tool calls are counted on each MCP replica. A principal with sessions on several replicas can make up to that
many times the limit; the session limit bounds how many.

Every number has a largest value: 2,147,483,647 for a count, 9,007,199,254,740,991 for rows and bytes, and
31,536,000 (a year) for seconds. A larger one is refused.

An agent removed from a workspace keeps nothing: admitted again, it starts with the workspace's defaults.

## When a limit is reached

The tool call is refused with `KRISHIV_AGENT_LIMIT_EXCEEDED`, and nothing ran. The error names the limit and its value;
for the fifth `run_query` at once that is `calls_at_once` and 4, and the client calls again when one of the four has
answered. *(design)* It also says when the limit resets and who can raise it. A new session over the session limit is
refused with `KRISHIV_MCP_RATE_LIMITED` and `details.limit = sessions`.

## Routes *(design)*

| Routes | What they do |
|---|---|
| `GET`, `PUT /api/v1/w/{ws}/settings/agents` | The workspace's defaults and its agent and MCP settings. |
| `GET`, `PUT /api/v1/w/{ws}/agents/{a}/limits` | One agent's numbers in this workspace. |
