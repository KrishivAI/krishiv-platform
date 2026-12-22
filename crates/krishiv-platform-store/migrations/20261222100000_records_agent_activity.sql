-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
-- AM-T8 (design/platform-specs/agents-and-mcp.md section 7.1): `agent_activity` holds one row per tool call through
-- the platform MCP (and, for refused calls, one per principal, tool, reason and minute with `refusal_count`),
-- partitioned by UTC day on `event_time`, positioned by the relay (readers read by position, never by time) and kept
-- for the audit period. A row is written once: the writer's replay of its spool inserts the same key and changes
-- nothing. No export writes it yet, so no cursor holds a partition.

SET lock_timeout = '5s';

CREATE TABLE agent_activity (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    event_time timestamptz NOT NULL,
    call_id text NOT NULL CHECK (call_id <> '' AND length(call_id) <= 64),
    event_date date NOT NULL GENERATED ALWAYS AS ((event_time AT TIME ZONE 'UTC')::date) STORED,
    principal_id text NOT NULL,
    principal_name text,
    principal_kind text NOT NULL CHECK (principal_kind IN ('person', 'service', 'agent')),
    actor_id text,
    actor_name text,
    actor_kind text CHECK (actor_kind IN ('service', 'agent')),
    conversation_id text,
    trace_id text,
    surface text NOT NULL CHECK (surface IN ('platform_mcp', 'sarathi_console', 'sarathi_mcp', 'sarathi_ask')),
    tool text NOT NULL CHECK (length(tool) <= 127),
    tool_class text NOT NULL CHECK (tool_class IN ('read', 'run', 'write')),
    vocabulary_version text NOT NULL,
    inputs_redacted text NOT NULL CHECK (octet_length(inputs_redacted) <= 4096),
    refusal_count bigint CHECK (refusal_count > 0),
    query_id text,
    rows_returned bigint CHECK (rows_returned >= 0),
    bytes_returned bigint CHECK (bytes_returned >= 0),
    ai_record_id text,
    outcome text NOT NULL CHECK (outcome IN ('ok', 'refused', 'error', 'proposed')),
    reason_class text CHECK (reason_class IN ('limit', 'class', 'grant', 'switch')),
    proposal_id text,
    latency_ms bigint NOT NULL CHECK (latency_ms >= 0),
    support_id text NOT NULL,
    insert_order bigint GENERATED ALWAYS AS IDENTITY,
    position bigint,
    positioned_at timestamptz,
    PRIMARY KEY (org_id, workspace_id, event_time, call_id),
    FOREIGN KEY (org_id, workspace_id) REFERENCES workspaces (org_id, id),
    CHECK ((position IS NULL) = (positioned_at IS NULL))
) PARTITION BY RANGE (event_time);
SELECT tenancy_apply('agent_activity', 'workspace', 'org_id',
                     ARRAY['org_id', 'workspace_id', 'event_time', 'position'], ARRAY['DELETE']);
SELECT position_apply('agent_activity');

CREATE SEQUENCE agent_activity_position AS bigint;
GRANT USAGE ON SEQUENCE agent_activity_position TO krishiv_platform_position;
GRANT SELECT (event_time) ON agent_activity TO krishiv_platform_position;
CREATE INDEX agent_activity_unstamped ON agent_activity (insert_order) WHERE position IS NULL;

INSERT INTO records_partitioned_tables (tbl, class, holder, partition_column, export_cursor)
VALUES ('agent_activity', 'audit', 'workspace', 'event_time', 'none');
SELECT records_partition_ensure();
