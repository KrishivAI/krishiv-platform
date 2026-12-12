-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv authors
-- CM-T1 (CM-A): the compute manager's tables: `computes`, `compute_members`, `compute_intervals` and
-- `compute_events`, and the router table's version counter (`router.md` section 4). The rest of section 2
-- comes with the work items that write it: `console_statements` with HQ1-1, `compute_claims` (the reconcile
-- queue's row, section 6.1) with CM-T4, `compute_policies` and `environments` in phase 2. Sizes are not stored
-- (section 2: config is their source).
--
-- Every table is a workspace table: key `(org_id, workspace_id, id)`, every foreign key includes the two tenancy
-- columns. `owner_principal` and `created_by` are principal ids; their key to `principals` comes when identity's
-- tables are on main (SH1-1). The cross-organization role has the helper's defaults here (`SELECT`, and `DELETE`
-- for the purge); the reconcile loop's writes (section 6.1) are CM-T4's and are named in its migration. History
-- rows (`compute_intervals`, `compute_events`) copy the compute's name, the member and the size, and hold no
-- foreign key to the rows they outlive; their retention is declared with the housekeeping loop's helper when it is
-- on main (reading CS10).
SET lock_timeout = '5s';

-- One row per compute (section 2). Soft delete: `deleted_at` while members drain; the name is free again at once
-- (the live-row index), the housekeeping loop removes the row 30 days after the last member is gone. Names are
-- unique by `name_key` = nfc(fold(nfc(name))), the key of workspaces and catalogs (catalog section 3.2), computed
-- in Rust by the catalog crate's `name_key` and written with the name; the live-row index is on the key.
-- `endpoint_label` is 128 random bits in base32, lower case, 26 characters (`router.md` section 1), never the id.
-- `generation` is TA4.5's version under this spec's name (section 10: the `ETag`, bumped on every change).
CREATE TABLE computes (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    id uuid NOT NULL,
    name text NOT NULL CHECK (name <> ''),
    name_key text NOT NULL CHECK (name_key <> ''),
    endpoint_label text NOT NULL CHECK (endpoint_label ~ '^[a-z2-7]{26}$'),
    -- An open list (section 1): `adaptive` comes with `router.md`.
    kind text NOT NULL CHECK (kind <> ''),
    size text NOT NULL CHECK (size <> ''),
    profile text NOT NULL CHECK (profile <> ''),
    backend text NOT NULL CHECK (backend IN ('local', 'docker', 'kubernetes', 'setu', 'registered', 'serverless')),
    -- `stable`, `lts`, `preview`, a minor line or an exact version (section 7.1).
    engine_setting text NOT NULL DEFAULT 'stable' CHECK (engine_setting <> ''),
    spark_version text NOT NULL CHECK (spark_version <> ''),
    -- Seconds; null is always on.
    idle_timeout integer CHECK (idle_timeout > 0),
    limits jsonb NOT NULL DEFAULT '{}' CHECK (jsonb_typeof(limits) = 'object'),
    environment_ref text,
    owner_principal uuid NOT NULL,
    -- Reserved (K10): always null in phase 1.
    managed_by uuid CHECK (managed_by IS NULL),
    -- Written only by a `platformd` module's own call, never by the API (section 6.2's workload rule).
    workload text CHECK (workload IN ('storage-meter')),
    -- `registered` only (sections 5.2, 7.2, 10).
    trusts_install_root boolean NOT NULL DEFAULT false,
    trust_stale boolean NOT NULL DEFAULT false,
    url text,
    flight_sql_url text,
    health_ok boolean NOT NULL DEFAULT false,
    health_checked_at timestamptz,
    health_reason text CHECK (health_reason IN ('not_checked', 'dns', 'connection_refused', 'timeout',
                                                'tls_refused', 'bad_answer')),
    desired_state text NOT NULL DEFAULT 'stopped' CHECK (desired_state IN ('running', 'stopped')),
    stop_reason text CHECK (stop_reason IN ('Spec', 'IdleStop', 'CrashLoop', 'CertificateUnavailable', 'Quota',
                                            'QueueEviction', 'Delete')),
    -- A projection written only by section 3.1's function (`krishiv_platform_computes::refusal`).
    start_refusal text CHECK (start_refusal IN ('deleted', 'plan', 'spending_cap', 'quota', 'crash_loop',
                                                'certificate_unavailable', 'stopped_by_user')),
    generation bigint NOT NULL DEFAULT 1,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    created_by uuid NOT NULL,
    deleted_at timestamptz,
    PRIMARY KEY (org_id, workspace_id, id),
    FOREIGN KEY (org_id, workspace_id) REFERENCES workspaces (org_id, id),
    CHECK (backend = 'registered' OR (url IS NULL AND flight_sql_url IS NULL AND NOT trusts_install_root
                                      AND NOT trust_stale AND NOT health_ok AND health_checked_at IS NULL
                                      AND health_reason IS NULL)),
    CHECK (backend <> 'registered' OR url IS NOT NULL),
    -- The stored forms of section 10, exactly (the API fills in the port): no parameter beyond `use_ssl=true`, so a
    -- bearer secret can never sit in `url`, its backups or audit `changes`, whatever path wrote the row.
    CHECK (url IS NULL OR url ~ '^sc://[^/;?#@[:space:]]+:[0-9]{1,5}/;use_ssl=true$'),
    CHECK (flight_sql_url IS NULL OR flight_sql_url ~ '^grpc\+tls://[^/;?#@[:space:]]+:[0-9]{1,5}$'),
    -- A deleted compute is stopped, and `deleted` is the refusal of a deleted compute and of no other (section 3.1,
    -- `deleted` first): the router acts on the stored word.
    CHECK (deleted_at IS NULL OR desired_state = 'stopped'),
    CHECK ((deleted_at IS NOT NULL) = (start_refusal IS NOT DISTINCT FROM 'deleted'))
);
CREATE UNIQUE INDEX computes_live_name ON computes (org_id, workspace_id, name_key) WHERE deleted_at IS NULL;
CREATE UNIQUE INDEX computes_endpoint_label ON computes (org_id, workspace_id, endpoint_label);
SELECT tenancy_apply('computes', 'workspace');

-- One row per member, one process lifetime (section 3): a start after a stop and every crash restart insert a new
-- row. Removed with its compute (the housekeeping loop's delete, the workspace purge). The database does not refuse
-- removing a compute whose member is not `stopped` or `failed`: the cascade would drop the only row with its
-- `backend_ref` and leave its open interval open, so the housekeeping delete and the purge check that themselves
-- (CM-T4 writes them; the orphan sweep of section 6.7 is the backstop for the process).
CREATE TABLE compute_members (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    id uuid NOT NULL,
    compute_id uuid NOT NULL,
    role text NOT NULL DEFAULT 'server' CHECK (role IN ('server', 'coordinator', 'worker')),
    size text NOT NULL CHECK (size <> ''),
    state text NOT NULL DEFAULT 'pending' CHECK (state IN ('pending', 'queued', 'starting', 'running', 'draining',
                                                           'stopped', 'failed')),
    state_reason text,
    address text,
    engine_version text,
    -- pid + process start time + port, container id, or object name: the backend's own.
    backend_ref jsonb CHECK (backend_ref IS NULL OR jsonb_typeof(backend_ref) = 'object'),
    -- The cloud warm path (`warm-pools.md` section 3.1).
    claim_id uuid,
    claim_epoch bigint,
    local_uid integer CHECK (local_uid >= 0),
    -- Set when the row is inserted, never changed (section 6.8's closed list).
    start_cause text NOT NULL CHECK (start_cause IN ('crash_restart', 'restart', 'resize', 'upgrade',
                                                     'platform_replace', 'scheduled', 'start', 'wake',
                                                     'statement')),
    accepts_new boolean NOT NULL,
    started_at timestamptz,
    ready_at timestamptz,
    last_seen_at timestamptz,
    -- `{spark_connect, flight_sql}`, each `host:port` or null (section 2); never `address`.
    client_endpoints jsonb CHECK (client_endpoints IS NULL OR jsonb_typeof(client_endpoints) = 'object'),
    generation bigint NOT NULL DEFAULT 1,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (org_id, workspace_id, id),
    FOREIGN KEY (org_id, workspace_id, compute_id) REFERENCES computes (org_id, workspace_id, id) ON DELETE CASCADE,
    CHECK ((claim_id IS NULL) = (claim_epoch IS NULL))
);
CREATE INDEX compute_members_compute ON compute_members (org_id, workspace_id, compute_id);
SELECT tenancy_apply('compute_members', 'workspace');

-- The billing record (section 9): written in the same fenced transaction as the member's state change (6.1).
-- `started_at` and `stopped_at` are observed times, not the transaction's. `start_kind` and `start_path` are set on
-- a member's first interval only.
CREATE TABLE compute_intervals (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    id uuid NOT NULL,
    compute_id uuid NOT NULL,
    compute_name text NOT NULL,
    member_id uuid NOT NULL,
    size text NOT NULL,
    started_at timestamptz NOT NULL,
    stopped_at timestamptz,
    stop_reason text,
    billable boolean NOT NULL,
    bill_reason text NOT NULL CHECK (bill_reason IN ('normal', 'replace_overlap', 'crash_restart', 'unused_start')),
    start_kind text CHECK (start_kind IN ('person', 'platform', 'crash')),
    start_path text CHECK (start_path IN ('cold', 'warm', 'retained')),
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (org_id, workspace_id, id),
    FOREIGN KEY (org_id, workspace_id) REFERENCES workspaces (org_id, id),
    CHECK (stopped_at IS NULL OR stopped_at >= started_at),
    CHECK ((start_kind IS NULL) = (start_path IS NULL))
);
-- At most one open interval per member.
CREATE UNIQUE INDEX compute_intervals_open ON compute_intervals (org_id, workspace_id, member_id)
    WHERE stopped_at IS NULL;
CREATE INDEX compute_intervals_compute ON compute_intervals (org_id, workspace_id, compute_id, started_at);
SELECT tenancy_apply('compute_intervals', 'workspace');

-- The compute's event history (section 13, K7): `seq` per compute, `reason` a stable word.
CREATE TABLE compute_events (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    id uuid NOT NULL,
    compute_id uuid NOT NULL,
    compute_name text NOT NULL,
    member_id uuid,
    seq bigint NOT NULL CHECK (seq > 0),
    reason text NOT NULL CHECK (reason <> ''),
    message text NOT NULL,
    actor text NOT NULL,
    at timestamptz NOT NULL,
    PRIMARY KEY (org_id, workspace_id, id),
    FOREIGN KEY (org_id, workspace_id) REFERENCES workspaces (org_id, id)
);
CREATE UNIQUE INDEX compute_events_seq ON compute_events (org_id, workspace_id, compute_id, seq);
SELECT tenancy_apply('compute_events', 'workspace');

-- The router table's version (`router.md` section 4): one row, taken with `UPDATE ... SET v = v + 1 RETURNING v`
-- in the transaction that changes a router row, so versions commit in order with no gap. Install-wide (`tenancy.md`
-- section 5's row: one number, no tenant's data). The application role takes it for `:stop`, `:start`, `DELETE`,
-- `PATCH` and the allowlist `PUT`; the reconcile loop's grant comes with CM-T4. The row lock is one lock for the
-- whole install: a caller takes the counter as its transaction's last statement. A trigger holds the one step the
-- spec allows, so no write can move the number back (a router would then miss every change until it caught up).
CREATE TABLE router_table_version (
    one boolean PRIMARY KEY DEFAULT true CHECK (one),
    v bigint NOT NULL DEFAULT 0 CHECK (v >= 0)
);
INSERT INTO router_table_version DEFAULT VALUES;
GRANT SELECT, UPDATE (v) ON router_table_version TO krishiv_platform_app;

CREATE FUNCTION router_table_version_step()
RETURNS trigger
LANGUAGE plpgsql
SET search_path = pg_catalog, public, pg_temp
AS $fn$
BEGIN
    IF NEW.v IS DISTINCT FROM OLD.v + 1 THEN
        RAISE EXCEPTION 'router_table_version moves by one: % to % refused', OLD.v, NEW.v
            USING ERRCODE = 'check_violation';
    END IF;
    RETURN NEW;
END
$fn$;
REVOKE EXECUTE ON FUNCTION router_table_version_step() FROM PUBLIC;
CREATE TRIGGER router_table_version_step BEFORE UPDATE ON router_table_version
    FOR EACH ROW EXECUTE FUNCTION router_table_version_step();
