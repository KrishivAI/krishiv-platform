-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv authors
--
-- records_history (AU-T1, O9a, 10.2 step 5): query_history, partitioned by UTC day on ended_at, and
-- ingest_positions; the list of partitioned record tables and records_partition_ensure().
-- records_partition_candidates() and records_partition_drop() come with AU-T4's records_audit: a drop writes its
-- record into install_audit_records, which that migration makes.

SET lock_timeout = '5s';

-- The record tables partitioned by day (section 10.2 step 5). Install-wide, the migration owner's; the
-- cross-organization role reads it for step 2's deletes, the housekeeping role never (it calls the functions).
-- A row is a table's retention declaration: its class, holder, the column it ages by and what holds its export.
CREATE TABLE records_partitioned_tables (
    tbl text PRIMARY KEY,
    class text NOT NULL CHECK (class IN ('audit', 'history', 'usage', 'samples')),
    holder text NOT NULL CHECK (holder IN ('workspace', 'organization', 'install')),
    partition_column name NOT NULL,
    export_cursor text NOT NULL CHECK (export_cursor IN ('workspace', 'organization', 'none')),
    CHECK (export_cursor IN (holder, 'none'))
);
GRANT SELECT ON records_partitioned_tables TO krishiv_platform_xorg;

-- system.query.history's rows in Postgres (system tables section 4.1, plus audit section 4's and section 7.4's
-- columns). A row the platform wrote for a lost member has seq null and its usage columns null. The "who"
-- columns, statement_text and submitted_at are null until the query's Submitted is ingested (section 4: a
-- Finished read before its Submitted; the fill replaces the row). The key is unique per partition only;
-- query_live (AU-T2) decides whether a query has ended.
CREATE TABLE query_history (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    compute_id text NOT NULL,
    session_id text NOT NULL,
    query_id text NOT NULL,
    ended_at timestamptz NOT NULL,
    compute_name text,
    member_id text NOT NULL,
    principal_id text,
    principal_name text,
    principal_kind text CHECK (principal_kind IN ('person', 'service', 'agent')),
    actor_id text,
    actor_name text,
    actor_kind text CHECK (actor_kind IN ('service', 'agent')),
    statement_class text,
    statement_text text,
    state text NOT NULL CHECK (state IN ('finished', 'failed', 'cancelled')),
    cancel_reason text,
    error_class text,
    submitted_at timestamptz,
    started_at timestamptz,
    queued_ns bigint,
    wall_ns bigint,
    cpu_ns bigint,
    peak_memory_bytes bigint,
    bytes_scanned bigint,
    rows_read bigint,
    files_read bigint,
    bytes_written bigint,
    rows_written bigint,
    files_written bigint,
    spill_bytes bigint,
    spill_files bigint,
    result_cache_hit boolean NOT NULL DEFAULT false,
    workload_class text,
    resource_group text,
    job_id text,
    job_run_id text,
    task_key text,
    task_repair_pass integer,
    task_attempt integer,
    tags jsonb NOT NULL DEFAULT '{}'::jsonb CHECK (jsonb_typeof(tags) = 'object'),
    trace_id text,
    tables_read text[],
    tables_written text[],
    fresh_to_at timestamptz,
    fresh_to_position text,
    space_id text,
    client_trace_id text,
    client_span_id text,
    estimate jsonb,
    transport text,
    seq bigint,
    ended_by text NOT NULL CHECK (ended_by IN ('engine', 'platform')),
    insert_order bigint GENERATED ALWAYS AS IDENTITY,
    position bigint,
    positioned_at timestamptz,
    PRIMARY KEY (org_id, workspace_id, compute_id, session_id, query_id, ended_at),
    FOREIGN KEY (org_id, workspace_id) REFERENCES workspaces (org_id, id),
    CHECK ((ended_by = 'platform') = (seq IS NULL)),
    CHECK ((position IS NULL) = (positioned_at IS NULL))
) PARTITION BY RANGE (ended_at);
-- The cross-organization role reads a records table's tenancy columns, its partition column and `position` only,
-- and deletes under one holder's settings (`tenancy.md` section 5 "Who deletes rows" (a)). Here also the row
-- key's `compute_id`, `session_id` and `query_id` (identifiers, no content): the ingest loop's replace below
-- deletes a row by its key.
SELECT tenancy_apply('query_history', 'workspace', 'org_id',
                     ARRAY['org_id', 'workspace_id', 'compute_id', 'session_id', 'query_id', 'ended_at', 'position'],
                     ARRAY['DELETE']);
-- A record table carries the relay's position: system.query.history's export reads after it.
SELECT position_apply('query_history');
-- The ingest loop writes this table as the cross-organization role, under the row's holder (audit section 4,
-- query_live): it inserts a row's content columns and replaces a row (a fill of the columns a late Submitted
-- brings, or a later engine end) as a DELETE and an INSERT in one transaction, so no role updates a record and a
-- changed row is a new row with a new position. Its DELETE is the helper's; this is its INSERT.
DO $grant$
BEGIN
    EXECUTE format('GRANT INSERT (%s) ON query_history TO krishiv_platform_xorg', (
        SELECT string_agg(quote_ident(attname), ', ' ORDER BY attnum) FROM pg_attribute
        WHERE attrelid = 'query_history'::regclass AND attnum > 0 AND NOT attisdropped
          AND attname NOT IN ('insert_order', 'position', 'positioned_at')));
END
$grant$;
-- The Queries page and search read a workspace's newest first (section 12).
CREATE INDEX query_history_newest ON query_history (org_id, workspace_id, ended_at DESC);
INSERT INTO records_partitioned_tables (tbl, class, holder, partition_column, export_cursor)
VALUES ('query_history', 'history', 'workspace', 'ended_at', 'workspace');

-- The collector's position per member and stream (section 3): the duplicate check, read by the ingest loop
-- through the cross-organization entry point (TA section 1.1 rule 3). position is the stream's own: for stream
-- events of a local member the pair {"generation", "line"}. Deleted 7 days after member_ended_at (AU-R17).
CREATE TABLE ingest_positions (
    org_id uuid NOT NULL REFERENCES organizations (id),
    compute_id text NOT NULL,
    member_id text NOT NULL,
    stream text NOT NULL,
    position jsonb NOT NULL CHECK (jsonb_typeof(position) = 'object'),
    updated_at timestamptz NOT NULL DEFAULT now(),
    member_ended_at timestamptz,
    final_at timestamptz,
    PRIMARY KEY (org_id, compute_id, member_id, stream)
);
SELECT tenancy_apply('ingest_positions', 'organization');

-- Makes each missing day partition of every listed table from today - 8 through today + 8 (UTC days on the
-- database's clock), under enabled and forced row security with no policy and no grant, so a partition is
-- reached only through its parent's policies. The advisory lock makes two calls at once make each partition
-- once. platformd calls it at start before /readyz is ready, and the records.partitions Work hourly.
-- Answers the number of partitions made.
CREATE FUNCTION records_partition_ensure()
RETURNS integer
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = pg_catalog, public, pg_temp
SET lock_timeout = '2s'
AS $fn$
DECLARE
    today constant date := (now() AT TIME ZONE 'UTC')::date;
    t record;
    d date;
    part text;
    made integer := 0;
BEGIN
    PERFORM pg_advisory_xact_lock(hashtext('records_partition_ensure'));
    FOR t IN SELECT tbl FROM records_partitioned_tables ORDER BY tbl LOOP
        FOR d IN SELECT generate_series(today - 8, today + 8, interval '1 day')::date LOOP
            part := format('%s_p%s', t.tbl, to_char(d, 'YYYYMMDD'));
            CONTINUE WHEN to_regclass(format('public.%I', part)) IS NOT NULL;
            EXECUTE format('CREATE TABLE public.%I PARTITION OF public.%I FOR VALUES FROM (%L) TO (%L)',
                           part, t.tbl, d::timestamp AT TIME ZONE 'UTC', (d + 1)::timestamp AT TIME ZONE 'UTC');
            EXECUTE format('ALTER TABLE public.%I ENABLE ROW LEVEL SECURITY', part);
            EXECUTE format('ALTER TABLE public.%I FORCE ROW LEVEL SECURITY', part);
            made := made + 1;
        END LOOP;
    END LOOP;
    RETURN made;
END
$fn$;
REVOKE EXECUTE ON FUNCTION records_partition_ensure() FROM PUBLIC;
GRANT EXECUTE ON FUNCTION records_partition_ensure() TO krishiv_platform_housekeeping;

SELECT records_partition_ensure();
