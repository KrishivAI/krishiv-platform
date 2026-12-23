-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
--
-- LI-1a: what was made from what. `lineage_events` holds one row per (source, target) pair of a record: nothing
-- updates it, and retention (class `history`) deletes from it. `lineage_edges` holds one row per (source, target,
-- kind), folded from the events in the same transaction, so that it outlives them. `lineage_view_edges` holds what a
-- view's current definition reads. `lineage_writers` says since when each source of lineage is recorded on this
-- install.
--
-- A node is stored as its parts (kind, id, branch, text) and as `source_node` / `target_node`: one short text that is
-- the node's identity, `<kind>:<id>[:<sha256 of the text>][@<branch>]`. The name is what the object was called when the
-- event happened, for display only. No foreign key to the objects: lineage outlives a dropped table.
SET lock_timeout = '5s';

CREATE TABLE lineage_events (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    id uuid NOT NULL,
    -- When the work was committed.
    at timestamptz NOT NULL,
    -- The start of that day in UTC: the partition column.
    day timestamptz NOT NULL,
    kind text NOT NULL CHECK (kind IN ('query', 'pipeline', 'refresh', 'ingest', 'sync')),
    event_source text NOT NULL CHECK (event_source IN ('engine', 'pipeline', 'refresh', 'ingest', 'sync')),
    -- `<run>/<stream>/<UTC day>/<hash of the nodes>/<part>`: the same record sent again has the same key.
    event_key text NOT NULL CHECK (length(event_key) BETWEEN 1 AND 512),
    source_node text NOT NULL CHECK (length(source_node) BETWEEN 1 AND 200),
    source_kind text NOT NULL CHECK (source_kind IN ('table', 'volume', 'outside', 'path')),
    source_id uuid,
    source_branch_id uuid,
    source_text text,
    source_name text,
    target_node text NOT NULL CHECK (length(target_node) BETWEEN 1 AND 200),
    target_kind text NOT NULL CHECK (target_kind IN ('table', 'volume', 'outside', 'path')),
    target_id uuid,
    target_branch_id uuid,
    target_text text,
    target_name text,
    compute_id text,
    session_id text,
    query_id text,
    principal_id text NOT NULL,
    principal_kind text NOT NULL CHECK (principal_kind IN ('person', 'service', 'agent')),
    job_id uuid,
    job_run_id uuid,
    pipeline_id uuid,
    -- Which columns came from which; null until column lineage exists.
    columns jsonb,
    -- The pipeline that wrote it was a copy of another one.
    is_copy boolean NOT NULL,
    insert_order bigint GENERATED ALWAYS AS IDENTITY,
    position bigint,
    positioned_at timestamptz,
    PRIMARY KEY (org_id, workspace_id, id, day),
    CONSTRAINT lineage_events_once
        UNIQUE (org_id, workspace_id, event_source, event_key, source_node, target_node, day),
    FOREIGN KEY (org_id, workspace_id) REFERENCES workspaces (org_id, id),
    CHECK (day = ((at AT TIME ZONE 'UTC')::date)::timestamp AT TIME ZONE 'UTC'),
    CHECK ((source_id IS NULL) = (source_kind = 'path')),
    CHECK ((target_id IS NULL) = (target_kind = 'path')),
    CHECK ((position IS NULL) = (positioned_at IS NULL))
) PARTITION BY RANGE (day);

SELECT tenancy_apply('lineage_events', 'workspace', 'org_id', ARRAY['org_id', 'workspace_id', 'day', 'insert_order', 'position'],
                     ARRAY['DELETE']);
SELECT position_apply('lineage_events');
CREATE SEQUENCE lineage_events_position AS bigint;
GRANT USAGE ON SEQUENCE lineage_events_position TO krishiv_platform_position;
GRANT SELECT (day) ON lineage_events TO krishiv_platform_position;
CREATE INDEX lineage_events_unstamped ON lineage_events (insert_order) WHERE position IS NULL;

INSERT INTO records_partitioned_tables (tbl, class, holder, partition_column, export_cursor)
VALUES ('lineage_events', 'history', 'workspace', 'day', 'workspace');
SELECT records_partition_ensure();

CREATE TABLE lineage_edges (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    source_node text NOT NULL CHECK (length(source_node) BETWEEN 1 AND 200),
    target_node text NOT NULL CHECK (length(target_node) BETWEEN 1 AND 200),
    kind text NOT NULL CHECK (kind IN ('query', 'pipeline', 'refresh', 'ingest', 'sync')),
    source_kind text NOT NULL CHECK (source_kind IN ('table', 'volume', 'outside', 'path')),
    source_id uuid,
    source_branch_id uuid,
    source_text text,
    source_name text,
    target_kind text NOT NULL CHECK (target_kind IN ('table', 'volume', 'outside', 'path')),
    target_id uuid,
    target_branch_id uuid,
    target_text text,
    target_name text,
    first_seen_at timestamptz NOT NULL,
    last_seen_at timestamptz NOT NULL,
    event_count bigint NOT NULL CHECK (event_count > 0),
    last_event_id uuid NOT NULL,
    last_principal_id text NOT NULL,
    PRIMARY KEY (org_id, workspace_id, source_node, target_node, kind),
    FOREIGN KEY (org_id, workspace_id) REFERENCES workspaces (org_id, id),
    CHECK (first_seen_at <= last_seen_at),
    CHECK ((source_id IS NULL) = (source_kind = 'path')),
    CHECK ((target_id IS NULL) = (target_kind = 'path'))
);
-- The primary key answers "what was made from this"; this one "what was this made from".
CREATE INDEX lineage_edges_target ON lineage_edges (org_id, workspace_id, target_node);
SELECT tenancy_apply('lineage_edges', 'workspace', 'org_id', ARRAY['org_id', 'workspace_id']);

-- One row per object that a view's current definition reads, replaced when the definition changes. The resolved name
-- stays with the row, because a rename or a drop of that name makes the stored answer unsure; files read by path have
-- none.
CREATE TABLE lineage_view_edges (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    view_id uuid NOT NULL,
    view_version bigint NOT NULL,
    source_node text NOT NULL CHECK (length(source_node) BETWEEN 1 AND 200),
    source_kind text NOT NULL CHECK (source_kind IN ('table', 'volume', 'outside', 'path')),
    source_id uuid,
    source_catalog text,
    source_schema text,
    source_object text,
    -- The name may mean something else by now; the edge is worked out again.
    incomplete boolean NOT NULL DEFAULT false,
    PRIMARY KEY (org_id, workspace_id, view_id, source_node),
    FOREIGN KEY (org_id, workspace_id) REFERENCES workspaces (org_id, id),
    CHECK ((source_id IS NULL) = (source_kind = 'path'))
);
CREATE INDEX lineage_view_edges_source ON lineage_view_edges (org_id, workspace_id, source_node);
CREATE INDEX lineage_view_edges_name
    ON lineage_view_edges (org_id, workspace_id, source_catalog, source_schema, source_object);
SELECT tenancy_apply('lineage_view_edges', 'workspace', 'org_id', ARRAY['org_id', 'workspace_id']);

-- Install-wide: a source of lineage is recorded from the first start of a version that has its writer. A source with
-- no row was never recorded here, which a reader must say rather than show an empty graph.
CREATE TABLE lineage_writers (
    source text PRIMARY KEY CHECK (source IN ('engine', 'pipeline', 'ingest', 'view', 'sync')),
    since timestamptz NOT NULL DEFAULT now()
);
GRANT SELECT, INSERT ON lineage_writers TO krishiv_platform_app;
