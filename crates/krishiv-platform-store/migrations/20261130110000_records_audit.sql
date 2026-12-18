-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv authors
--
-- records_audit (AU-T4, O12a, 5.1 to 5.4; tenancy.md section 5): the three audit record tables (workspace,
-- organization, install), partitioned by UTC day on `at` and positioned by the relay; the three denial counter
-- tables and the two functions of the install one; the retention settings and legal holds. The plan defaults
-- (`records_retention_defaults`), records_partition_candidates() and records_partition_drop() need
-- `organizations.plan` and the export cursors, and come with AU-T8.

SET lock_timeout = '5s';

-- A workspace's audit records (section 5.3's fields). Never updated by any role: the application role inserts
-- the content columns only (position_apply), the relay stamps the position, housekeeping deletes past the period.
-- `id` is the record's id (rendered `aud_...` by the API); `repeat_count` is set on a summary record only
-- (section 5.4). A failed action names why (`reason_class`).
CREATE TABLE audit_records (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    at timestamptz NOT NULL,
    id uuid NOT NULL,
    source text NOT NULL CHECK (source IN ('platform', 'engine')),
    principal_id text,
    principal_name text,
    principal_kind text CHECK (principal_kind IN ('person', 'service', 'agent')),
    actor_id text,
    actor_name text,
    actor_kind text CHECK (actor_kind IN ('service', 'agent')),
    token_id text,
    on_behalf_of text,
    client_ip inet,
    user_agent text,
    client text CHECK (client IN ('console', 'cli', 'api', 'mcp', 'engine')),
    action text NOT NULL CHECK (action ~ '^[a-z][a-z0-9_]*(\.[a-z][a-z0-9_]*)+$' AND length(action) <= 127),
    object_kind text,
    object_id text,
    object_name text,
    privilege text,
    outcome text NOT NULL CHECK (outcome IN ('allowed', 'denied', 'failed')),
    reason_class text,
    chain jsonb,
    changes jsonb CHECK (jsonb_typeof(changes) = 'array'),
    details jsonb CHECK (jsonb_typeof(details) = 'object'),
    support_id text,
    trace_id text,
    compute_id text,
    session_id text,
    query_id text,
    repeat_count bigint CHECK (repeat_count > 0),
    insert_order bigint GENERATED ALWAYS AS IDENTITY,
    position bigint,
    positioned_at timestamptz,
    PRIMARY KEY (org_id, workspace_id, at, id),
    FOREIGN KEY (org_id, workspace_id) REFERENCES workspaces (org_id, id),
    CHECK (outcome <> 'failed' OR reason_class IS NOT NULL),
    CHECK ((position IS NULL) = (positioned_at IS NULL))
) PARTITION BY RANGE (at);
-- The cross-organization role reads a records table's tenancy columns, its partition column and `position` only,
-- and deletes under one holder's settings (`tenancy.md` section 5 "Who deletes rows" (a)).
SELECT tenancy_apply('audit_records', 'workspace', 'org_id', ARRAY['org_id', 'workspace_id', 'at', 'position'],
                     ARRAY['DELETE']);
SELECT position_apply('audit_records');
-- The Audit page and search read a workspace's newest first (section 12): the primary key, scanned backward.
-- The housekeeping loop's retention.apply record and the denial sweep's summaries, written as the
-- cross-organization role under the holder's settings (tenancy.md section 5 "Who deletes rows" (d); section 5.4).
DO $grant$
BEGIN
    EXECUTE format('GRANT INSERT (%s) ON audit_records TO krishiv_platform_xorg', (
        SELECT string_agg(quote_ident(attname), ', ' ORDER BY attnum) FROM pg_attribute
        WHERE attrelid = 'audit_records'::regclass AND attnum > 0 AND NOT attisdropped
          AND attname NOT IN ('insert_order', 'position', 'positioned_at')));
END
$grant$;
INSERT INTO records_partitioned_tables (tbl, class, holder, partition_column, export_cursor)
VALUES ('audit_records', 'audit', 'workspace', 'at', 'workspace');

-- The organization's own actions (members, workspaces, settings, retention, holds, billing), sign-ins whose
-- organization is known (section 5.1 rule 3) and the summaries of org_audit_denial_counts. As audit_records,
-- without the workspace.
CREATE TABLE org_audit_records (
    org_id uuid NOT NULL REFERENCES organizations (id),
    at timestamptz NOT NULL,
    id uuid NOT NULL,
    source text NOT NULL CHECK (source IN ('platform', 'engine')),
    principal_id text,
    principal_name text,
    principal_kind text CHECK (principal_kind IN ('person', 'service', 'agent')),
    actor_id text,
    actor_name text,
    actor_kind text CHECK (actor_kind IN ('service', 'agent')),
    token_id text,
    on_behalf_of text,
    client_ip inet,
    user_agent text,
    client text CHECK (client IN ('console', 'cli', 'api', 'mcp', 'engine')),
    action text NOT NULL CHECK (action ~ '^[a-z][a-z0-9_]*(\.[a-z][a-z0-9_]*)+$' AND length(action) <= 127),
    object_kind text,
    object_id text,
    object_name text,
    privilege text,
    outcome text NOT NULL CHECK (outcome IN ('allowed', 'denied', 'failed')),
    reason_class text,
    chain jsonb,
    changes jsonb CHECK (jsonb_typeof(changes) = 'array'),
    details jsonb CHECK (jsonb_typeof(details) = 'object'),
    support_id text,
    trace_id text,
    compute_id text,
    session_id text,
    query_id text,
    repeat_count bigint CHECK (repeat_count > 0),
    insert_order bigint GENERATED ALWAYS AS IDENTITY,
    position bigint,
    positioned_at timestamptz,
    PRIMARY KEY (org_id, at, id),
    CHECK (outcome <> 'failed' OR reason_class IS NOT NULL),
    CHECK ((position IS NULL) = (positioned_at IS NULL))
) PARTITION BY RANGE (at);
-- As audit_records': its columns read, and the hourly retention delete under the holder's settings (step 2).
SELECT tenancy_apply('org_audit_records', 'organization', 'org_id', ARRAY['org_id', 'at', 'position'],
                     ARRAY['DELETE']);
SELECT position_apply('org_audit_records');
-- As audit_records': the retention.apply record and the plan route's organization.update ("Who deletes rows" (d)).
DO $grant$
BEGIN
    EXECUTE format('GRANT INSERT (%s) ON org_audit_records TO krishiv_platform_xorg', (
        SELECT string_agg(quote_ident(attname), ', ' ORDER BY attnum) FROM pg_attribute
        WHERE attrelid = 'org_audit_records'::regclass AND attnum > 0 AND NOT attisdropped
          AND attname NOT IN ('insert_order', 'position', 'positioned_at')));
END
$grant$;
INSERT INTO records_partitioned_tables (tbl, class, holder, partition_column, export_cursor)
VALUES ('org_audit_records', 'audit', 'organization', 'at', 'organization');

-- Failed sign-ins with no organization (section 5.1 rule 3) and the summaries of install_denial_counts. On the
-- install-wide list but under forced row security (tenancy.md section 5, TA findings 74, 83, 84): the application
-- role inserts and reads nothing (the sign-in path runs before any identity, never through the cross-organization
-- pool); the cross-organization role reads; the migration owner inserts through install_denial_sweep() alone; the
-- relay stamps the position. So a SELECT granted to the application role by mistake returns no row. Its export
-- cursor comes with the install's export (AU-T8), so until then a drop does not wait on one.
CREATE TABLE install_audit_records (
    at timestamptz NOT NULL,
    id uuid NOT NULL,
    source text NOT NULL CHECK (source IN ('platform', 'engine')),
    principal_id text,
    principal_name text,
    principal_kind text CHECK (principal_kind IN ('person', 'service', 'agent')),
    actor_id text,
    actor_name text,
    actor_kind text CHECK (actor_kind IN ('service', 'agent')),
    token_id text,
    on_behalf_of text,
    client_ip inet,
    user_agent text,
    client text CHECK (client IN ('console', 'cli', 'api', 'mcp', 'engine')),
    action text NOT NULL CHECK (action ~ '^[a-z][a-z0-9_]*(\.[a-z][a-z0-9_]*)+$' AND length(action) <= 127),
    object_kind text,
    object_id text,
    object_name text,
    privilege text,
    outcome text NOT NULL CHECK (outcome IN ('allowed', 'denied', 'failed')),
    reason_class text,
    chain jsonb,
    changes jsonb CHECK (jsonb_typeof(changes) = 'array'),
    details jsonb CHECK (jsonb_typeof(details) = 'object'),
    support_id text,
    trace_id text,
    compute_id text,
    session_id text,
    query_id text,
    repeat_count bigint CHECK (repeat_count > 0),
    insert_order bigint GENERATED ALWAYS AS IDENTITY,
    position bigint,
    positioned_at timestamptz,
    PRIMARY KEY (at, id),
    CHECK (outcome <> 'failed' OR reason_class IS NOT NULL),
    CHECK ((position IS NULL) = (positioned_at IS NULL))
) PARTITION BY RANGE (at);
ALTER TABLE install_audit_records ENABLE ROW LEVEL SECURITY;
ALTER TABLE install_audit_records FORCE ROW LEVEL SECURITY;
CREATE POLICY app_insert ON install_audit_records FOR INSERT TO krishiv_platform_app WITH CHECK (true);
CREATE POLICY owner_insert ON install_audit_records FOR INSERT TO krishiv_platform_owner WITH CHECK (true);
CREATE POLICY cross_org_read ON install_audit_records FOR SELECT TO krishiv_platform_xorg USING (true);
GRANT SELECT ON install_audit_records TO krishiv_platform_xorg;
SELECT position_apply('install_audit_records', false);
INSERT INTO records_partitioned_tables (tbl, class, holder, partition_column, export_cursor)
VALUES ('install_audit_records', 'audit', 'install', 'at', 'none');

-- Section 5.4's counters, one row per key and minute, for keys inside one workspace: the identical key of a data
-- denial or a counted call, and the router's (workspace, source address, name) and (workspace, name). `count` is
-- the rows written under the key plus the denials its cap stopped; the housekeeping sweep deletes a past minute's
-- row and writes its summary. Never an audit row.
CREATE TABLE audit_denial_counts (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    key_hash bytea NOT NULL CHECK (length(key_hash) = 32),
    minute timestamptz NOT NULL CHECK (minute = date_trunc('minute', minute)),
    key_level text NOT NULL CHECK (key_level IN ('identical', 'workspace_name')),
    principal_id text,
    action text,
    object_id text,
    reason_class text,
    source_address inet,
    name text,
    count bigint NOT NULL DEFAULT 0,
    rows_written bigint NOT NULL DEFAULT 0,
    last_record_id uuid,
    PRIMARY KEY (org_id, workspace_id, key_hash, minute),
    FOREIGN KEY (org_id, workspace_id) REFERENCES workspaces (org_id, id),
    CHECK (rows_written >= 0 AND count >= rows_written)
);
SELECT tenancy_apply('audit_denial_counts', 'workspace');
-- The denial sweep finds each step's holder by the oldest due minute of either counter table, with no holder set
-- (`sweep_denials`): each side of the lookup's `UNION ALL` is one ordered probe of this index under its own
-- `LIMIT 1`, where the primary keys would scan and sort both whole tables once per holder.
CREATE INDEX audit_denial_counts_minute ON audit_denial_counts (minute);

-- The counters of keys that span workspaces or have none: the principal over all objects, a failed sign-in's
-- three keys when its organization is known. The name tried is kept as a hash only.
CREATE TABLE org_audit_denial_counts (
    org_id uuid NOT NULL REFERENCES organizations (id),
    key_hash bytea NOT NULL CHECK (length(key_hash) = 32),
    minute timestamptz NOT NULL CHECK (minute = date_trunc('minute', minute)),
    key_level text NOT NULL CHECK (key_level IN ('identical', 'principal', 'source_address', 'organization')),
    principal_id text,
    action text,
    object_id text,
    reason_class text,
    source_address inet,
    name_hash bytea CHECK (length(name_hash) = 32),
    count bigint NOT NULL DEFAULT 0,
    rows_written bigint NOT NULL DEFAULT 0,
    last_record_id uuid,
    PRIMARY KEY (org_id, key_hash, minute),
    CHECK (rows_written >= 0 AND count >= rows_written)
);
-- The denial sweep deletes a past minute's counters under each holder's settings (section 5.4); it reads them
-- with no holder set to find the holders that have any.
SELECT tenancy_apply('org_audit_denial_counts', 'organization', 'org_id', ARRAY['table'], ARRAY['DELETE']);
CREATE INDEX org_audit_denial_counts_minute ON org_audit_denial_counts (minute);

-- The counters of failed sign-ins with no organization. Install-wide with no row security: its grants are its
-- wall. No role but the migration owner writes a row, through the two functions below; the cross-organization
-- role reads it.
CREATE TABLE install_denial_counts (
    key_hash bytea NOT NULL CHECK (length(key_hash) = 32),
    minute timestamptz NOT NULL CHECK (minute = date_trunc('minute', minute)),
    key_level text NOT NULL CHECK (key_level IN ('identical', 'source_address', 'install')),
    source_address inet,
    name_hash bytea CHECK (length(name_hash) = 32),
    count bigint NOT NULL DEFAULT 0,
    rows_written bigint NOT NULL DEFAULT 0,
    last_record_id uuid,
    PRIMARY KEY (key_hash, minute),
    CHECK (rows_written >= 0 AND count >= rows_written)
);
GRANT SELECT ON install_denial_counts TO krishiv_platform_xorg;

-- The minute a denial is counted in (section 5.4): the database clock's, read once per denial, so no caller names
-- one. Both counting paths read it here (`count_denial` and `install_denial_count`), one source. A definer only so
-- that the catalog check's one list of executable functions holds it; it reads no table. The store tests replace
-- it in their own database with a fixed minute (`TestDb::freeze_denial_minute`), so a case's calls never split
-- over two minutes on a slow runner.
CREATE FUNCTION records_denial_minute()
RETURNS timestamptz
LANGUAGE sql
SECURITY DEFINER
SET search_path = pg_catalog, public, pg_temp
AS $fn$ SELECT date_trunc('minute', clock_timestamp()) $fn$;
REVOKE EXECUTE ON FUNCTION records_denial_minute() FROM PUBLIC;
GRANT EXECUTE ON FUNCTION records_denial_minute() TO krishiv_platform_app;

-- Counts one failed sign-in with no organization (section 5.4) and answers whether its record is written: true,
-- and the caller inserts the install_audit_records row `record_id` in the same transaction; false, and the
-- denial is only counted. `keys` is the chain widest first, `[{"level": "install"}, {"level":
-- "source_address", "source_address": <inet>}, {"level": "identical", "source_address": <inet>, "name_hash":
-- <64 hex>}]`; the function hashes each key from its level and fields, so a caller cannot split one key in two
-- or name a minute (the minute is `records_denial_minute()`'s). Caps 1,000, 100 and 10 rows a minute. The rows are
-- locked one at a time, widest first, so two callers never deadlock; at the first key whose cap is reached the
-- denial adds to that row's count alone and makes no narrower row.
CREATE FUNCTION install_denial_count(keys jsonb, record_id uuid)
RETURNS boolean
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = pg_catalog, public, pg_temp
AS $fn$
DECLARE
    levels constant text[] := ARRAY['install', 'source_address', 'identical'];
    caps constant bigint[] := ARRAY[1000, 100, 10];
    this_minute constant timestamptz := records_denial_minute();
    k jsonb;
    i integer := 0;
    address inet;
    given inet;
    name_h bytea;
    h bytea;
    hashes bytea[] := '{}';
    written bigint;
BEGIN
    IF record_id IS NULL OR keys IS NULL OR jsonb_typeof(keys) <> 'array' OR jsonb_array_length(keys) <> 3 THEN
        RAISE EXCEPTION 'install_denial_count: keys is the three-key chain install, source_address, identical'
            USING ERRCODE = 'invalid_parameter_value';
    END IF;
    FOR k IN SELECT e FROM jsonb_array_elements(keys) WITH ORDINALITY AS t(e, n) ORDER BY n LOOP
        i := i + 1;
        IF jsonb_typeof(k) <> 'object' OR k->>'level' IS DISTINCT FROM levels[i] THEN
            RAISE EXCEPTION 'install_denial_count: key % is not %', i, levels[i]
                USING ERRCODE = 'invalid_parameter_value';
        END IF;
        IF i >= 2 THEN
            BEGIN
                given := (k->>'source_address')::inet;
            EXCEPTION WHEN invalid_text_representation THEN
                RAISE EXCEPTION 'install_denial_count: key % has a source_address that is not an address', i
                    USING ERRCODE = 'invalid_parameter_value';
            END;
            IF given IS NOT NULL AND masklen(given) <> (CASE family(given) WHEN 4 THEN 32 ELSE 128 END) THEN
                RAISE EXCEPTION 'install_denial_count: key % names a network, not one address', i
                    USING ERRCODE = 'invalid_parameter_value';
            END IF;
            IF i = 2 THEN
                address := given;
            ELSIF given IS DISTINCT FROM address THEN
                RAISE EXCEPTION 'install_denial_count: the identical key names another source address'
                    USING ERRCODE = 'invalid_parameter_value';
            END IF;
            IF address IS NULL THEN
                RAISE EXCEPTION 'install_denial_count: key % has no source_address', i
                    USING ERRCODE = 'invalid_parameter_value';
            END IF;
        END IF;
        IF i = 3 THEN
            name_h := decode(k->>'name_hash', 'hex');
            IF name_h IS NULL OR length(name_h) <> 32 THEN
                RAISE EXCEPTION 'install_denial_count: the identical key has no 32-byte name_hash'
                    USING ERRCODE = 'invalid_parameter_value';
            END IF;
        END IF;
        h := sha256(convert_to(concat_ws(E'\x1f', levels[i], host(address), encode(name_h, 'hex')), 'UTF8'));
        INSERT INTO install_denial_counts (key_hash, minute, key_level, source_address, name_hash)
        VALUES (h, this_minute, levels[i], address, name_h)
        ON CONFLICT (key_hash, minute) DO NOTHING;
        SELECT c.rows_written INTO STRICT written FROM install_denial_counts c
        WHERE c.key_hash = h AND c.minute = this_minute FOR UPDATE;
        IF written >= caps[i] THEN
            UPDATE install_denial_counts c SET count = c.count + 1
            WHERE c.key_hash = h AND c.minute = this_minute;
            RETURN false;
        END IF;
        hashes := hashes || h;
    END LOOP;
    UPDATE install_denial_counts c
    SET count = c.count + 1, rows_written = c.rows_written + 1, last_record_id = record_id
    WHERE c.minute = this_minute AND c.key_hash = ANY (hashes);
    RETURN true;
END
$fn$;
REVOKE EXECUTE ON FUNCTION install_denial_count(jsonb, uuid) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION install_denial_count(jsonb, uuid) TO krishiv_platform_app;

-- Sweeps up to `batch` counter rows of minutes that ended at least 2 minutes ago (a row committed late is swept
-- by a later call): each is deleted and, when its cap stopped denials (`count - rows_written` above zero), one
-- summary record goes into install_audit_records, in the same statement. A second sweep at once deletes nothing
-- of what the first holds, so a summary is written once; a sweep killed before its commit leaves the rows for
-- the next. A summary's `at` is the sweep's time (so it falls in a partition that exists); `details.minute` is the
-- minute it counts. Answers the number of counter rows deleted; fewer than `batch` means nothing past is left.
CREATE FUNCTION install_denial_sweep(batch integer)
RETURNS integer
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = pg_catalog, public, pg_temp
AS $fn$
DECLARE
    swept integer;
BEGIN
    IF batch IS NULL OR batch < 1 OR batch > 10000 THEN
        RAISE EXCEPTION 'install_denial_sweep: batch is 1 to 10000, not %', batch
            USING ERRCODE = 'invalid_parameter_value';
    END IF;
    WITH due AS (
        SELECT c.key_hash, c.minute FROM install_denial_counts c
        WHERE c.minute <= clock_timestamp() - interval '3 minutes'
        ORDER BY c.minute, c.key_hash
        LIMIT batch
        FOR UPDATE SKIP LOCKED
    ), gone AS (
        DELETE FROM install_denial_counts c USING due
        WHERE c.key_hash = due.key_hash AND c.minute = due.minute
        RETURNING c.*
    ), summaries AS (
        INSERT INTO install_audit_records (at, id, source, client_ip, action, outcome, reason_class, details,
                                           repeat_count)
        SELECT clock_timestamp(), gen_random_uuid(), 'platform', g.source_address, 'auth.sign_in', 'denied',
               'many_attempts',
               jsonb_strip_nulls(jsonb_build_object(
                   'minute', g.minute, 'key_level', g.key_level, 'name_hash', encode(g.name_hash, 'hex'),
                   'last_record_id', g.last_record_id)),
               g.count - g.rows_written
        FROM gone g WHERE g.count > g.rows_written
    )
    SELECT count(*)::integer INTO swept FROM gone;
    RETURN swept;
END
$fn$;
REVOKE EXECUTE ON FUNCTION install_denial_sweep(integer) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION install_denial_sweep(integer) TO krishiv_platform_xorg;

-- A workspace's own retention period per class, within the plan's bound (section 10.1); no row means the
-- organization's.
CREATE TABLE retention_settings (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    class text NOT NULL CHECK (class IN ('audit', 'history', 'usage', 'samples')),
    days integer NOT NULL CHECK (days > 0),
    set_by text NOT NULL,
    version bigint NOT NULL DEFAULT 1,
    PRIMARY KEY (org_id, workspace_id, class),
    FOREIGN KEY (org_id, workspace_id) REFERENCES workspaces (org_id, id)
);
SELECT tenancy_apply('retention_settings', 'workspace');

-- The organization's period per class; no row means the plan's default.
CREATE TABLE org_retention_settings (
    org_id uuid NOT NULL REFERENCES organizations (id),
    class text NOT NULL CHECK (class IN ('audit', 'history', 'usage', 'samples')),
    days integer NOT NULL CHECK (days > 0),
    set_by text NOT NULL,
    version bigint NOT NULL DEFAULT 1,
    PRIMARY KEY (org_id, class)
);
SELECT tenancy_apply('org_retention_settings', 'organization');

-- Legal holds (section 10.4): while one is not lifted, no record of the organization is deleted.
CREATE TABLE legal_holds (
    org_id uuid NOT NULL REFERENCES organizations (id),
    id uuid NOT NULL,
    reason text NOT NULL,
    set_by text NOT NULL,
    set_at timestamptz NOT NULL DEFAULT now(),
    lifted_at timestamptz,
    PRIMARY KEY (org_id, id),
    CHECK (lifted_at IS NULL OR lifted_at >= set_at)
);
SELECT tenancy_apply('legal_holds', 'organization');

-- The three audit tables' day partitions, from today - 8 to today + 8.
SELECT records_partition_ensure();
