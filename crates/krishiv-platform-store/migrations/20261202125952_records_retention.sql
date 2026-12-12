-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv authors
--
-- records_retention (AU-T8, 10.1, 10.2 steps 3 and 5; tenancy.md section 5): organizations.plan, the two export
-- cursor tables (no writer yet: AU-M1 and O12a's Iceberg export add them, so until then every holder has exported
-- nothing), the plan defaults, and records_partition_candidates() and records_partition_drop(). The migration
-- owner reads the six tables the drop needs through select-only policies.

SET lock_timeout = '5s';

-- The organization's plan (tenancy.md section 5). Not an enum: a new plan is one migration that replaces the
-- constraint and inserts its records_retention_defaults rows. The default serves the open edition only.
ALTER TABLE organizations ADD COLUMN plan text NOT NULL DEFAULT 'open',
    ADD CONSTRAINT organizations_plan_check CHECK (plan IN ('open', 'trial', 'pro', 'ultra', 'enterprise'));

-- A workspace table's Iceberg export position, one row per table per workspace (section 6.4). position is the
-- last relay position exported, never a row id or a time.
CREATE TABLE system_exports (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    table_name text NOT NULL,
    position bigint,
    snapshot_id bigint,
    state text,
    last_error_class text,
    last_run_at timestamptz,
    files_since_compaction integer NOT NULL DEFAULT 0 CHECK (files_since_compaction >= 0),
    PRIMARY KEY (org_id, workspace_id, table_name),
    FOREIGN KEY (org_id, workspace_id) REFERENCES workspaces (org_id, id)
);
SELECT tenancy_apply('system_exports', 'workspace');

-- The readers of org_audit_records' position, one row per target (section 4): iceberg (every edition), parquet
-- and otlp (section 11's export). Only the iceberg row holds a partition drop.
CREATE TABLE org_audit_exports (
    org_id uuid NOT NULL REFERENCES organizations (id),
    target text NOT NULL CHECK (target IN ('iceberg', 'parquet', 'otlp')),
    position bigint,
    snapshot_id bigint,
    state text,
    last_error_class text,
    last_run_at timestamptz,
    files_since_compaction integer NOT NULL DEFAULT 0 CHECK (files_since_compaction >= 0),
    PRIMARY KEY (org_id, target)
);
SELECT tenancy_apply('org_audit_exports', 'organization');

-- The plan defaults of section 10.1, install-wide, written only by migrations. `install` is the installation's
-- own records (install tables). days null is "by contract" (enterprise): with no settings row, kept.
CREATE TABLE records_retention_defaults (
    plan text NOT NULL CHECK (plan IN ('open', 'trial', 'pro', 'ultra', 'enterprise', 'install')),
    class text NOT NULL CHECK (class IN ('audit', 'history', 'usage', 'samples')),
    days integer CHECK (days > 0),
    PRIMARY KEY (plan, class)
);
-- The application role reads it for the Retention page and the API's bound check; the cross-organization role for
-- step 2's deletes, which read the period in effect with no holder set.
GRANT SELECT ON records_retention_defaults TO krishiv_platform_app, krishiv_platform_xorg;
INSERT INTO records_retention_defaults (plan, class, days) VALUES
    ('trial', 'audit', 1), ('trial', 'history', 1), ('trial', 'usage', 1), ('trial', 'samples', 1),
    ('pro', 'audit', 365), ('pro', 'history', 30), ('pro', 'usage', 365), ('pro', 'samples', 7),
    ('ultra', 'audit', 365), ('ultra', 'history', 365), ('ultra', 'usage', 365), ('ultra', 'samples', 30),
    ('enterprise', 'audit', NULL), ('enterprise', 'history', NULL), ('enterprise', 'usage', NULL),
    ('enterprise', 'samples', NULL),
    ('open', 'audit', 365), ('open', 'history', 90), ('open', 'usage', 400), ('open', 'samples', 30),
    ('install', 'audit', 365);

-- The migration owner's reads for the partition functions (section 10.2 step 5): exactly these six tables.
CREATE POLICY owner_read ON retention_settings FOR SELECT TO krishiv_platform_owner USING (true);
CREATE POLICY owner_read ON org_retention_settings FOR SELECT TO krishiv_platform_owner USING (true);
CREATE POLICY owner_read ON legal_holds FOR SELECT TO krishiv_platform_owner USING (true);
CREATE POLICY owner_read ON organizations FOR SELECT TO krishiv_platform_owner USING (true);
CREATE POLICY owner_read ON system_exports FOR SELECT TO krishiv_platform_owner USING (true);
CREATE POLICY owner_read ON org_audit_exports FOR SELECT TO krishiv_platform_owner USING (true);

-- The period in effect of one class per holder (section 10.1's order), for the two definer functions below; no
-- EXECUTE holder, so only they (as the migration owner) call it. A workspace holder answers a row per workspace
-- with its own setting and a row per organization (workspace_id null) that every other workspace of it uses; an
-- organization holder only the latter; an install holder one row. days null is kept for good: a legal hold, a
-- plan with no defaults row, or "by contract" with no setting. A setting is clamped to its plan's bound on read
-- (the open edition has none), and to 36,500 days (the store's MAX_DAYS), so no stored number puts
-- `today - days` out of date's range. capped applies Postgres's 30 days to every class but audit (ST11).
CREATE FUNCTION records_holder_days(cls text, hold text, capped boolean)
RETURNS TABLE (org_id uuid, workspace_id uuid, days integer)
LANGUAGE sql
STABLE
SET search_path = pg_catalog, public, pg_temp
AS $fn$
    WITH orgs AS (
        SELECT o.id, o.plan, d.days AS def, d.plan IS NOT NULL AS has_def,
               EXISTS (SELECT 1 FROM public.legal_holds h WHERE h.org_id = o.id AND h.lifted_at IS NULL) AS held
        FROM public.organizations o
        LEFT JOIN public.records_retention_defaults d ON d.plan = o.plan AND d.class = cls
        WHERE hold IN ('workspace', 'organization')
    ), raw AS (
        SELECT o.id AS org_id, NULL::uuid AS workspace_id, o.plan, o.def, o.has_def, o.held,
               CASE WHEN s.days IS NULL THEN NULL ELSE least(s.days, 36500) END AS setting
        FROM orgs o
        LEFT JOIN public.org_retention_settings s ON s.org_id = o.id AND s.class = cls
        UNION ALL
        SELECT o.id, s.workspace_id, o.plan, o.def, o.has_def, o.held, least(s.days, 36500)
        FROM orgs o
        JOIN public.retention_settings s ON s.org_id = o.id AND s.class = cls
        WHERE hold = 'workspace'
    ), eff AS (
        SELECT r.org_id, r.workspace_id,
               CASE WHEN r.held OR NOT r.has_def THEN NULL
                    WHEN r.setting IS NULL THEN r.def
                    WHEN r.def IS NULL OR r.plan = 'open' THEN r.setting
                    ELSE least(r.setting, r.def) END AS days
        FROM raw r
        UNION ALL
        SELECT NULL, NULL, (SELECT d.days FROM public.records_retention_defaults d
                            WHERE d.plan = 'install' AND d.class = cls)
        WHERE hold = 'install'
    )
    SELECT e.org_id, e.workspace_id,
           CASE WHEN e.days IS NOT NULL AND capped AND cls <> 'audit' THEN least(e.days, 30) ELSE e.days END
    FROM eff e
$fn$;
REVOKE EXECUTE ON FUNCTION records_holder_days(text, text, boolean) FROM PUBLIC;

-- The oldest day a listed table keeps (step 3): today - 8, or older by the longest capped period of any holder;
-- null when some holder keeps for good or there is no holder at all (nothing is dropped on an empty read).
CREATE FUNCTION records_oldest_kept(t public.records_partitioned_tables, today date)
RETURNS date
LANGUAGE sql
STABLE
SET search_path = pg_catalog, public, pg_temp
AS $fn$
    SELECT CASE WHEN count(*) = 0 OR bool_or(h.days IS NULL) THEN NULL
                ELSE today - greatest(8, max(h.days)) END
    FROM public.records_holder_days(t.class, t.holder, t.export_cursor <> 'none') h
$fn$;
REVOKE EXECUTE ON FUNCTION records_oldest_kept(public.records_partitioned_tables, date) FROM PUBLIC;

-- The (tbl, day) pairs worth trying once a run: each listed table's existing partitions (pg_inherits and each
-- bound) whose day is before its oldest kept day, oldest first. Drops nothing.
CREATE FUNCTION records_partition_candidates()
RETURNS TABLE (tbl text, day date)
LANGUAGE sql
STABLE
SECURITY DEFINER
SET search_path = pg_catalog, public, pg_temp
SET lock_timeout = '2s'
AS $fn$
    WITH listed AS (
        SELECT t.tbl, public.records_oldest_kept(t, (now() AT TIME ZONE 'UTC')::date) AS oldest
        FROM public.records_partitioned_tables t
    ), parts AS (
        SELECT l.tbl, l.oldest,
               (substring(pg_get_expr(c.relpartbound, c.oid) FROM $re$FROM \('([^']+)'\)$re$)::timestamptz
                   AT TIME ZONE 'UTC')::date AS day
        FROM listed l
        JOIN pg_inherits i ON i.inhparent = format('public.%I', l.tbl)::regclass
        JOIN pg_class c ON c.oid = i.inhrelid
    )
    SELECT p.tbl, p.day FROM parts p WHERE p.oldest IS NOT NULL AND p.day < p.oldest ORDER BY p.day, p.tbl
$fn$;
REVOKE EXECUTE ON FUNCTION records_partition_candidates() FROM PUBLIC;
GRANT EXECUTE ON FUNCTION records_partition_candidates() TO krishiv_platform_housekeeping;

-- Detaches and drops one table's partition of one day (step 5). Answers dropped, kept (step 3 checked again),
-- unexported (a row inside its holder's uncapped period that its cursor has not taken: position null, no cursor
-- row, or past the cursor), busy (lock_timeout), absent or unknown. After the detach: NO FORCE ROW LEVEL
-- SECURITY, then the unexported check, then the count, the records.partition_drop record and the drop, so a
-- dropped day and its record commit together; unexported rolls the detach back.
CREATE FUNCTION records_partition_drop(tbl text, day date)
RETURNS text
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = pg_catalog, public, pg_temp
SET lock_timeout = '2s'
AS $fn$
DECLARE
    today constant date := (now() AT TIME ZONE 'UTC')::date;
    t public.records_partitioned_tables;
    -- The partition's quoted name as text, never a regclass printed later: a drop of the same day that commits in
    -- between makes a name raise undefined_table (answered absent), where a regclass would print a bare OID.
    part text;
    oldest date;
    held boolean;
    n bigint;
BEGIN
    SELECT * INTO t FROM public.records_partitioned_tables r WHERE r.tbl = records_partition_drop.tbl;
    IF NOT FOUND THEN
        RETURN 'unknown';
    END IF;
    SELECT format('public.%I', c.relname) INTO part
    FROM pg_inherits i JOIN pg_class c ON c.oid = i.inhrelid
    WHERE i.inhparent = format('public.%I', t.tbl)::regclass
      AND (substring(pg_get_expr(c.relpartbound, c.oid) FROM $re$FROM \('([^']+)'\)$re$)::timestamptz
              AT TIME ZONE 'UTC')::date = records_partition_drop.day;
    IF part IS NULL THEN
        RETURN 'absent';
    END IF;
    oldest := public.records_oldest_kept(t, today);
    IF oldest IS NULL OR records_partition_drop.day >= oldest THEN
        RETURN 'kept';
    END IF;
    BEGIN
        EXECUTE format('ALTER TABLE public.%I DETACH PARTITION %s', t.tbl, part);
        EXECUTE format('ALTER TABLE %s NO FORCE ROW LEVEL SECURITY', part);
        IF t.export_cursor = 'workspace' THEN
            EXECUTE format($q$SELECT EXISTS (
                SELECT 1 FROM %s r
                LEFT JOIN public.system_exports x
                    ON x.org_id = r.org_id AND x.workspace_id = r.workspace_id AND x.table_name = %L
                LEFT JOIN public.records_holder_days(%L, 'workspace', false) w
                    ON w.org_id = r.org_id AND w.workspace_id = r.workspace_id
                LEFT JOIN public.records_holder_days(%L, 'workspace', false) o
                    ON o.org_id = r.org_id AND o.workspace_id IS NULL
                WHERE (r.position IS NULL OR x.org_id IS NULL OR x.position IS NULL OR r.position > x.position)
                  AND (coalesce(w.days, o.days) IS NULL OR %L::date >= %L::date - coalesce(w.days, o.days)))$q$,
                part, t.tbl, t.class, t.class, records_partition_drop.day, today) INTO held;
        ELSIF t.export_cursor = 'organization' THEN
            EXECUTE format($q$SELECT EXISTS (
                SELECT 1 FROM %s r
                LEFT JOIN public.org_audit_exports x ON x.org_id = r.org_id AND x.target = 'iceberg'
                LEFT JOIN public.records_holder_days(%L, 'organization', false) o ON o.org_id = r.org_id
                WHERE (r.position IS NULL OR x.org_id IS NULL OR x.position IS NULL OR r.position > x.position)
                  AND (o.days IS NULL OR %L::date >= %L::date - o.days))$q$,
                part, t.class, records_partition_drop.day, today) INTO held;
        ELSE
            held := false;
        END IF;
        IF held THEN
            RAISE EXCEPTION 'unexported' USING ERRCODE = 'KR001';
        END IF;
        EXECUTE format('SELECT count(*) FROM %s', part) INTO n;
        INSERT INTO public.install_audit_records (at, id, source, action, outcome, details)
        VALUES (clock_timestamp(), gen_random_uuid(), 'platform', 'records.partition_drop', 'allowed',
                jsonb_build_object('table', t.tbl, 'partition_day', records_partition_drop.day, 'rows', n));
        EXECUTE format('DROP TABLE %s', part);
    EXCEPTION
        WHEN lock_not_available THEN
            RETURN 'busy';
        -- A drop of the same day that committed while this one waited for the parent's lock: the partition named
        -- above is gone.
        WHEN undefined_table THEN
            RETURN 'absent';
        WHEN SQLSTATE 'KR001' THEN
            RETURN 'unexported';
    END;
    RETURN 'dropped';
END
$fn$;
REVOKE EXECUTE ON FUNCTION records_partition_drop(text, date) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION records_partition_drop(text, date) TO krishiv_platform_housekeeping;
