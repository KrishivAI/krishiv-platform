-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv authors
-- The first migration (TN0-1): the roles check, the policy helper, the install-wide tables of the first edition,
-- `organizations` and `workspaces`. (tenancy), (compatibility), (store);
SET lock_timeout = '5s';

-- Migrations run as the migration owner only, and the five roles exist before the first one (they are made by
-- `krishiv_platform_store::roles::BOOTSTRAP_SQL`, run once by the install's database admin).
DO $check$
BEGIN
    IF current_user <> 'krishiv_platform_owner' THEN
        RAISE EXCEPTION 'krishiv-platform migrations run as krishiv_platform_owner, not as %', current_user;
    END IF;
    IF (SELECT count(*) FROM pg_roles WHERE rolname IN (
            'krishiv_platform_owner', 'krishiv_platform_app', 'krishiv_platform_xorg',
            'krishiv_platform_housekeeping', 'krishiv_platform_position')) <> 5 THEN
        RAISE EXCEPTION 'krishiv-platform: the five database roles are missing; run the role bootstrap first';
    END IF;
    -- .3: Postgres 16 or later (security_invoker views and the forced row security the tests pin).
    IF current_setting('server_version_num')::int < 160000 THEN
        RAISE EXCEPTION 'krishiv-platform: Postgres % is older than 16, the oldest server it runs on',
            current_setting('server_version');
    END IF;
    -- The bootstrap changes nothing on a role that exists, so the attributes are read, not assumed: none of the
    -- five may skip a policy, make roles or databases, replicate, or hold a membership. The same query is
    -- `krishiv_platform_store::roles::role_faults`, which `migrate()` runs first.
    IF EXISTS (
        SELECT 1 FROM pg_roles r
        WHERE r.rolname IN ('krishiv_platform_owner', 'krishiv_platform_app', 'krishiv_platform_xorg',
                            'krishiv_platform_housekeeping', 'krishiv_platform_position')
          AND (r.rolsuper OR r.rolbypassrls OR r.rolcreaterole OR r.rolcreatedb OR r.rolreplication
               OR EXISTS (SELECT 1 FROM pg_auth_members m WHERE m.member = r.oid))) THEN
        RAISE EXCEPTION 'krishiv-platform: a database role is a superuser, bypasses row security, may create '
            'roles or databases, replicates or is a member of another role; see krishiv doctor';
    END IF;
END
$check$;

-- No role of ours may create in schema public. A database made on Postgres 15 or later grants nothing there; one
-- upgraded from 14 or earlier keeps `CREATE` for `PUBLIC`, which would let the application role make tables no
-- policy covers, and functions in the schema every definer function searches. The revoke needs the schema's owner
-- (or the database's, as `pg_database_owner`); when the migration owner is not, the check below refuses instead of
-- going on.
REVOKE CREATE ON SCHEMA public FROM PUBLIC;
DO $public$
BEGIN
    IF EXISTS (
        SELECT 1 FROM unnest(ARRAY['krishiv_platform_app', 'krishiv_platform_xorg', 'krishiv_platform_housekeeping',
                                   'krishiv_platform_position']) AS r(name)
        WHERE has_schema_privilege(r.name, 'public', 'CREATE')) THEN
        RAISE EXCEPTION 'krishiv-platform: a role other than the migration owner may create in schema public; '
            'run REVOKE CREATE ON SCHEMA public FROM PUBLIC as the schema owner';
    END IF;
END
$public$;

-- The policy helper: the one place a tenancy policy's text is written. Every tenant table of every later
-- migration is made with it. It runs as its caller (the migration owner) and no other role may call it.
--
-- Every function of ours names `pg_temp` last in its `search_path`: unnamed, Postgres searches it first for
-- tables, and any role may make a temporary table, so a temporary `setup_links` would shadow the real one inside a
-- `SECURITY DEFINER` function and a trigger on it would run as the owner. The catalog check asserts the setting.
CREATE FUNCTION tenancy_apply(tbl regclass, kind text, org_col name DEFAULT 'org_id')
RETURNS void
LANGUAGE plpgsql
SET search_path = pg_catalog, public, pg_temp
AS $fn$
DECLARE
    org_expr constant text := 'nullif(current_setting(''krishiv.org_id'', true), '''')::uuid';
    ws_expr constant text := 'nullif(current_setting(''krishiv.workspace_id'', true), '''')::uuid';
    cond text;
BEGIN
    IF kind = 'workspace' THEN
        cond := format('%I = %s AND workspace_id = %s', org_col, org_expr, ws_expr);
    ELSIF kind = 'organization' THEN
        cond := format('%I = %s', org_col, org_expr);
    ELSE
        RAISE EXCEPTION 'tenancy_apply: kind is workspace or organization, not %', kind;
    END IF;
    EXECUTE format('ALTER TABLE %s ENABLE ROW LEVEL SECURITY', tbl);
    EXECUTE format('ALTER TABLE %s FORCE ROW LEVEL SECURITY', tbl);
    EXECUTE format('CREATE POLICY tenancy ON %s TO krishiv_platform_app USING (%s) WITH CHECK (%s)',
                   tbl, cond, cond);
    EXECUTE format('CREATE POLICY cross_org ON %s TO krishiv_platform_xorg USING (true) WITH CHECK (true)', tbl);
    EXECUTE format('GRANT SELECT, INSERT, UPDATE, DELETE ON %s TO krishiv_platform_app, krishiv_platform_xorg',
                   tbl);
END
$fn$;
REVOKE EXECUTE ON FUNCTION tenancy_apply(regclass, text, name) FROM PUBLIC;

-- The schema's compatibility row: the schema's release and the oldest release that may run on it. Every release's
-- migration set updates it.
CREATE TABLE schema_compat (
    one boolean PRIMARY KEY DEFAULT true CHECK (one),
    schema_release text NOT NULL,
    oldest_release text NOT NULL
);
INSERT INTO schema_compat (schema_release, oldest_release) VALUES ('0.1', '0.1');
GRANT SELECT ON schema_compat TO krishiv_platform_app, krishiv_platform_xorg;

-- The install's own settings; in the open edition the one organization's id, its region and cell.
CREATE TABLE install_settings (
    key text PRIMARY KEY,
    value text NOT NULL,
    version bigint NOT NULL DEFAULT 1,
    set_by text,
    set_at timestamptz NOT NULL DEFAULT now()
);
GRANT SELECT ON install_settings TO krishiv_platform_app;
GRANT SELECT, INSERT, UPDATE ON install_settings TO krishiv_platform_xorg;

-- Setup and recovery links: they exist before any organization. Only their SHA-256 is stored.
CREATE TABLE setup_links (
    hash bytea PRIMARY KEY,
    kind text NOT NULL CHECK (kind IN ('setup', 'recover')),
    expires_at timestamptz NOT NULL,
    used_at timestamptz
);
GRANT INSERT, DELETE ON setup_links TO krishiv_platform_xorg;
-- Housekeeping deletes the expired rows, and a `WHERE` needs `SELECT` on the column it reads.
GRANT SELECT (expires_at) ON setup_links TO krishiv_platform_xorg;

CREATE FUNCTION setup_link_redeem(link_hash bytea)
RETURNS text
LANGUAGE sql
SECURITY DEFINER
SET search_path = pg_catalog, public, pg_temp
AS $fn$
    UPDATE setup_links SET used_at = clock_timestamp()
    WHERE hash = link_hash AND used_at IS NULL AND expires_at > clock_timestamp()
    RETURNING kind
$fn$;
REVOKE EXECUTE ON FUNCTION setup_link_redeem(bytea) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION setup_link_redeem(bytea) TO krishiv_platform_app;

-- Public halves of the token signing keys. The issuer `files` is never a row here.
CREATE TABLE signing_keys (
    issuer text NOT NULL CHECK (issuer IN ('platform', 'app-identity')),
    kid text NOT NULL,
    public_key bytea NOT NULL,
    state text NOT NULL CHECK (state IN ('next', 'current', 'previous', 'retired')),
    not_before timestamptz NOT NULL,
    retired_at timestamptz,
    PRIMARY KEY (issuer, kid)
);
GRANT SELECT ON signing_keys TO krishiv_platform_app;

CREATE FUNCTION signing_key_put(key_issuer text, key_kid text, key_public bytea, key_state text,
                                key_not_before timestamptz, key_retired_at timestamptz)
RETURNS void
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = pg_catalog, public, pg_temp
AS $fn$
DECLARE
    states constant text[] := ARRAY['next', 'current', 'previous', 'retired'];
    held_key bytea;
    held_state text;
BEGIN
    IF key_issuer IS NULL OR key_issuer NOT IN ('platform', 'app-identity') THEN
        RAISE EXCEPTION 'signing_key_put: issuer % is refused (only platform and app-identity; never files)',
            key_issuer USING ERRCODE = 'check_violation';
    END IF;
    -- : a key goes `next`, `current`, `previous`, `retired`, never back, so a retired key (rule 2: after a
    -- suspected compromise every token of it fails) cannot be made to verify again; `retired_at`, once set, is
    -- kept. The same state again is accepted (a repeated publish).
    SELECT public_key, state INTO held_key, held_state
    FROM signing_keys WHERE issuer = key_issuer AND kid = key_kid FOR UPDATE;
    IF FOUND AND held_key = key_public
       AND array_position(states, key_state) < array_position(states, held_state) THEN
        RAISE EXCEPTION 'signing_key_put: kid % of issuer % is %; a key never goes back to %', key_kid, key_issuer,
            held_state, key_state USING ERRCODE = 'check_violation';
    END IF;
    INSERT INTO signing_keys (issuer, kid, public_key, state, not_before, retired_at)
    VALUES (key_issuer, key_kid, key_public, key_state, key_not_before, key_retired_at)
    ON CONFLICT (issuer, kid) DO UPDATE
        SET state = EXCLUDED.state, retired_at = coalesce(signing_keys.retired_at, EXCLUDED.retired_at)
        WHERE signing_keys.public_key = EXCLUDED.public_key
          AND array_position(states, EXCLUDED.state) >= array_position(states, signing_keys.state);
    -- A `kid` already held by another public key changes no row: say so, or the caller would record a key as
    -- published that no verifier has.
    -- A concurrent put of the same kid that committed first is seen here (the conflict waited for it), so the
    -- reason is read again: the same public key in a later state is "never goes back", not "another key".
    IF NOT FOUND THEN
        SELECT public_key, state INTO held_key, held_state
        FROM signing_keys WHERE issuer = key_issuer AND kid = key_kid;
        IF held_key = key_public THEN
            RAISE EXCEPTION 'signing_key_put: kid % of issuer % is %; a key never goes back to %', key_kid,
                key_issuer, held_state, key_state USING ERRCODE = 'check_violation';
        END IF;
        RAISE EXCEPTION 'signing_key_put: kid % of issuer % is held by another public key', key_kid, key_issuer
            USING ERRCODE = 'unique_violation';
    END IF;
END
$fn$;
REVOKE EXECUTE ON FUNCTION signing_key_put(text, text, bytea, text, timestamptz, timestamptz) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION signing_key_put(text, text, bytea, text, timestamptz, timestamptz)
    TO krishiv_platform_xorg;

-- The event relay's one lease row: a table of its own, made here, and no role may insert another.
CREATE TABLE relay_lease (
    one boolean PRIMARY KEY DEFAULT true CHECK (one),
    holder text,
    expires_at timestamptz
);
INSERT INTO relay_lease DEFAULT VALUES;
GRANT SELECT, UPDATE ON relay_lease TO krishiv_platform_xorg;
GRANT SELECT, UPDATE (holder) ON relay_lease TO krishiv_platform_position;

-- Every workspace label ever given in a region; never deleted from.
CREATE TABLE endpoint_labels (
    region text NOT NULL,
    label text NOT NULL,
    PRIMARY KEY (region, label)
);
GRANT INSERT ON endpoint_labels TO krishiv_platform_app;
GRANT SELECT ON endpoint_labels TO krishiv_platform_xorg;

-- Organizations: an organization table whose tenancy column is its own id.
CREATE TABLE organizations (
    id uuid PRIMARY KEY,
    kind text NOT NULL DEFAULT 'customer' CHECK (kind IN ('customer', 'operations')),
    name text NOT NULL,
    name_key text NOT NULL,
    state text NOT NULL DEFAULT 'active' CHECK (state IN ('active', 'suspended', 'deleting')),
    cell text NOT NULL DEFAULT 'local',
    region text,
    host_label text,
    created_at timestamptz NOT NULL DEFAULT now(),
    deleted_at timestamptz,
    purge_after timestamptz,
    version bigint NOT NULL DEFAULT 1
);
-- A host name is one organization's in a cell (the cross-organization unique list, tenancy.md section 4 rule 5).
CREATE UNIQUE INDEX organizations_cell_host_label ON organizations (cell, host_label);
SELECT tenancy_apply('organizations', 'organization', 'id');

-- Workspaces: an organization table.
CREATE TABLE workspaces (
    org_id uuid NOT NULL REFERENCES organizations (id),
    id uuid NOT NULL,
    name text NOT NULL,
    name_key text NOT NULL,
    endpoint_label text NOT NULL,
    region text NOT NULL,
    state text NOT NULL DEFAULT 'creating' CHECK (state IN ('creating', 'active', 'deleting')),
    created_by uuid,
    created_at timestamptz NOT NULL DEFAULT now(),
    deleted_at timestamptz,
    purge_after timestamptz,
    version bigint NOT NULL DEFAULT 1,
    PRIMARY KEY (org_id, id),
    FOREIGN KEY (region, endpoint_label) REFERENCES endpoint_labels (region, label)
);
-- A router name is one workspace's in a region (the cross-organization unique list).
CREATE UNIQUE INDEX workspaces_region_endpoint_label ON workspaces (region, endpoint_label);
CREATE UNIQUE INDEX workspaces_live_name ON workspaces (org_id, name_key) WHERE deleted_at IS NULL;
SELECT tenancy_apply('workspaces', 'organization');
