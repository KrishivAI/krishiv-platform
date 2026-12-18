-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv authors
-- XO1-2: the cross-organization role's two modes (Amendment A1; `tenancy.md` sections 5 and 6). With no holder
-- set the role reads every organization and writes nothing; with a holder set it reads and writes only that
-- holder, through the table's one `tenancy` policy. Its write grants are named per table: `DELETE` on a workspace
-- table by default (the purge), every other one a line below or in its table's migration.
SET lock_timeout = '5s';

-- The helper's new signature. A `CREATE OR REPLACE` with more arguments would make a second, overloaded function
-- and leave the old one callable (with its `FOR ALL` policy), so the old one is dropped first.
DROP FUNCTION tenancy_apply(regclass, text, name);

-- `xorg_select`: `{table}` (the default) grants the cross-organization role `SELECT` on the table; a list of
-- columns grants it `SELECT` on those columns only (a records table passes its tenancy columns, its partition
-- column and `position`, `tenancy.md` section 5 "Who deletes rows" (a)). `xorg_writes`: the commands the role may
-- run under a holder's settings; null means the kind's default, `DELETE` for a workspace table and none for an
-- organization table. A column grant (an `UPDATE (col)`) is never an argument: it is a line in the table's
-- migration naming its loop and spec row, and an entry of the catalog check's list.
CREATE FUNCTION tenancy_apply(tbl regclass, kind text, org_col name DEFAULT 'org_id',
                              xorg_select text[] DEFAULT ARRAY['table'], xorg_writes text[] DEFAULT NULL)
RETURNS void
LANGUAGE plpgsql
SET search_path = pg_catalog, public, pg_temp
AS $fn$
DECLARE
    org_expr constant text := 'nullif(current_setting(''krishiv.org_id'', true), '''')::uuid';
    ws_expr constant text := 'nullif(current_setting(''krishiv.workspace_id'', true), '''')::uuid';
    cond text;
    writes text[];
BEGIN
    IF kind = 'workspace' THEN
        cond := format('%I = %s AND workspace_id = %s', org_col, org_expr, ws_expr);
        writes := coalesce(xorg_writes, ARRAY['DELETE']);
    ELSIF kind = 'organization' THEN
        cond := format('%I = %s', org_col, org_expr);
        writes := coalesce(xorg_writes, ARRAY[]::text[]);
    ELSE
        RAISE EXCEPTION 'tenancy_apply: kind is workspace or organization, not %', kind;
    END IF;
    IF xorg_select IS NULL OR cardinality(xorg_select) = 0 THEN
        RAISE EXCEPTION 'tenancy_apply: xorg_select is {table} or a list of columns, not empty';
    END IF;
    IF EXISTS (SELECT 1 FROM unnest(writes) w WHERE w IS NULL OR w NOT IN ('INSERT', 'UPDATE', 'DELETE'))
       OR cardinality(writes) <> (SELECT count(DISTINCT w) FROM unnest(writes) w) THEN
        RAISE EXCEPTION 'tenancy_apply: xorg_writes lists INSERT, UPDATE or DELETE, each once, not %', writes;
    END IF;
    EXECUTE format('ALTER TABLE %s ENABLE ROW LEVEL SECURITY', tbl);
    EXECUTE format('ALTER TABLE %s FORCE ROW LEVEL SECURITY', tbl);
    EXECUTE format('CREATE POLICY tenancy ON %s TO krishiv_platform_app, krishiv_platform_xorg '
                   'USING (%s) WITH CHECK (%s)', tbl, cond, cond);
    EXECUTE format('CREATE POLICY cross_org ON %s FOR SELECT TO krishiv_platform_xorg '
                   'USING (nullif(current_setting(''krishiv.org_id'', true), '''') IS NULL)', tbl);
    EXECUTE format('GRANT SELECT, INSERT, UPDATE, DELETE ON %s TO krishiv_platform_app', tbl);
    IF xorg_select = ARRAY['table'] THEN
        EXECUTE format('GRANT SELECT ON %s TO krishiv_platform_xorg', tbl);
    ELSE
        EXECUTE format('GRANT SELECT (%s) ON %s TO krishiv_platform_xorg',
                       (SELECT string_agg(format('%I', c), ', ') FROM unnest(xorg_select) c), tbl);
    END IF;
    IF cardinality(writes) > 0 THEN
        EXECUTE format('GRANT %s ON %s TO krishiv_platform_xorg', array_to_string(writes, ', '), tbl);
    END IF;
END
$fn$;
REVOKE EXECUTE ON FUNCTION tenancy_apply(regclass, text, name, text[], text[]) FROM PUBLIC;

-- Every tenant table made before this migration: the same policies and grants the new helper writes with its
-- defaults. Each table's `tenancy` policy keeps its own expressions (`organizations` compares `id`); only its roles
-- change. A workspace table is one whose `tenancy` policy reads `krishiv.workspace_id`, not one with a
-- `workspace_id` column (an organization table may carry a nullable one); the catalog check reads it the same way.
DO $tables$
DECLARE
    t record;
BEGIN
    FOR t IN
        SELECT c.oid::regclass AS tbl,
               EXISTS (SELECT 1 FROM pg_policy q WHERE q.polrelid = c.oid AND q.polname = 'tenancy'
                       AND pg_get_expr(q.polqual, q.polrelid) LIKE '%krishiv.workspace_id%') AS workspace
        FROM pg_policy p JOIN pg_class c ON c.oid = p.polrelid JOIN pg_namespace n ON n.oid = c.relnamespace
        WHERE n.nspname = 'public' AND p.polname = 'cross_org'
        ORDER BY c.relname
    LOOP
        EXECUTE format('DROP POLICY cross_org ON %s', t.tbl);
        EXECUTE format('CREATE POLICY cross_org ON %s FOR SELECT TO krishiv_platform_xorg '
                       'USING (nullif(current_setting(''krishiv.org_id'', true), '''') IS NULL)', t.tbl);
        EXECUTE format('ALTER POLICY tenancy ON %s TO krishiv_platform_app, krishiv_platform_xorg', t.tbl);
        EXECUTE format('REVOKE INSERT, UPDATE, DELETE ON %s FROM krishiv_platform_xorg', t.tbl);
        IF t.workspace THEN
            EXECUTE format('GRANT DELETE ON %s TO krishiv_platform_xorg', t.tbl);
        END IF;
    END LOOP;
END
$tables$;

-- The role's named writes on `workspaces` (design note item 4; each under the holder's settings):
-- the workspace create's `creating` -> `active` (`tenancy.md` section 6 "Create").
GRANT UPDATE (state, version) ON workspaces TO krishiv_platform_xorg;
-- a failed create's removal and the purge's last row (section 6 "Create", "Delete").
GRANT DELETE ON workspaces TO krishiv_platform_xorg;
