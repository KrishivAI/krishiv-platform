-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv authors
--
-- records_query_live (AU-T3, O9a, section 12 "Query history"): one row per query the collector has seen, `queued`
-- or `running` until its end, then `ended` (kept 8 days for the duplicate check, never deleted at the end). AU-T3
-- makes the table and reads it (the Queries page's live phase); AU-T2's ingest loop writes it (its upsert, the
-- interval close and the sweep), with the grants it needs.

SET lock_timeout = '5s';

-- The key is query_history's, a plain unique key here (not partitioned): this table decides whether a query has
-- ended. seq is the highest event applied and is never null (the platform's end keeps it). The "who" columns,
-- statement_text and submitted_at are null until the query's Submitted is ingested (a Finished read first).
CREATE TABLE query_live (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    compute_id text NOT NULL,
    session_id text NOT NULL,
    query_id text NOT NULL,
    member_id text NOT NULL,
    state text NOT NULL CHECK (state IN ('queued', 'running', 'ended')),
    principal_id text,
    principal_name text,
    principal_kind text CHECK (principal_kind IN ('person', 'service', 'agent')),
    actor_id text,
    actor_name text,
    actor_kind text CHECK (actor_kind IN ('service', 'agent')),
    statement_class text,
    statement_text text,
    submitted_at timestamptz,
    started_at timestamptz,
    ended_at timestamptz,
    ended_by text CHECK (ended_by IN ('engine', 'platform')),
    job_id text,
    job_run_id text,
    task_key text,
    space_id text,
    seq bigint NOT NULL,
    updated_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (org_id, workspace_id, compute_id, session_id, query_id),
    FOREIGN KEY (org_id, workspace_id) REFERENCES workspaces (org_id, id),
    CHECK ((state = 'ended') = (ended_at IS NOT NULL)),
    CHECK ((state = 'ended') = (ended_by IS NOT NULL))
);
-- The cross-organization role reads the tenancy columns and the row key only, and deletes under one holder's
-- settings (tenancy.md section 5 (a)); the ingest loop's own grants come with AU-T2.
SELECT tenancy_apply('query_live', 'workspace', 'org_id',
                     ARRAY['org_id', 'workspace_id', 'compute_id', 'session_id', 'query_id'],
                     ARRAY['DELETE']);
-- The Queries page reads a workspace's live queries newest first (section 12: by submitted_at descending, then the
-- query key); a row whose Submitted is not ingested yet sorts last. Partial: with the status filter bound as a
-- parameter, a generic plan cannot prove it implies `state <> 'ended'` and may scan instead; live rows are few.
CREATE INDEX query_live_newest ON query_live (org_id, workspace_id, submitted_at DESC NULLS LAST)
    WHERE state <> 'ended';
-- One query by its engine id (GET .../queries/{query_id}), live and history alike.
CREATE INDEX query_live_by_query ON query_live (org_id, workspace_id, query_id);
-- On the partitioned parent this locks each partition against writes while it builds (CONCURRENTLY is refused on a
-- parent). Harmless before an install holds history; a later release that indexes a large history builds the index
-- per partition CONCURRENTLY, then attaches it.
CREATE INDEX query_history_by_query ON query_history (org_id, workspace_id, query_id);
