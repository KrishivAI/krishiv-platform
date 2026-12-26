-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
-- Automatic table maintenance (catalog spec section 8.2): one row per run of one kind over one table. The planner
-- queues runs, an executor claims them, and the ended rows stay as the table's maintenance history for 90 days (the
-- last one that covers the table's commits for longer).
SET lock_timeout = '5s';

CREATE TABLE maintenance_runs (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    id uuid NOT NULL,
    table_id uuid NOT NULL,
    kind text NOT NULL CHECK (kind IN ('expiry', 'compaction')),
    state text NOT NULL DEFAULT 'queued'
        CHECK (state IN ('queued', 'held', 'running', 'succeeded', 'failed', 'skipped')),
    dry_run boolean NOT NULL DEFAULT false,
    -- The table's weekly slot: not claimed before this time.
    not_before timestamptz NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    started_at timestamptz,
    -- A running run whose lease has passed goes back to the queue.
    lease_until timestamptz,
    -- Set anew by each claim: only its holder renews, holds or finishes the run.
    claim_id uuid,
    finished_at timestamptz,
    -- Who let a held run go on.
    released_by uuid,
    released_at timestamptz,
    result jsonb CHECK (jsonb_typeof(result) = 'object'),
    error_class text,
    PRIMARY KEY (org_id, workspace_id, id),
    CHECK ((state = 'running') = (lease_until IS NOT NULL)),
    CHECK (state <> 'running' OR claim_id IS NOT NULL),
    CHECK ((released_by IS NULL) = (released_at IS NULL))
);
-- One run of a kind waits per table, and one run of any kind runs on it, so expiry and compaction never overlap.
CREATE UNIQUE INDEX maintenance_runs_waiting ON maintenance_runs (org_id, workspace_id, table_id, kind)
    WHERE state IN ('queued', 'held');
CREATE UNIQUE INDEX maintenance_runs_running ON maintenance_runs (org_id, workspace_id, table_id)
    WHERE state = 'running';
CREATE INDEX maintenance_runs_due ON maintenance_runs (not_before) WHERE state = 'queued';
CREATE INDEX maintenance_runs_history ON maintenance_runs (org_id, workspace_id, table_id, kind, not_before);
-- The planner's search for ended runs past their 90 days, over all workspaces.
CREATE INDEX maintenance_runs_ended ON maintenance_runs (finished_at) WHERE finished_at IS NOT NULL;
SELECT tenancy_apply('maintenance_runs', 'workspace');

-- A deleted table takes its runs with it, in the same transaction, whichever statement deleted it. It runs as the
-- caller, under the caller's tenancy.
CREATE FUNCTION objects_maintenance_runs()
RETURNS trigger
LANGUAGE plpgsql
SET search_path = pg_catalog, public, pg_temp
AS $fn$
BEGIN
    DELETE FROM maintenance_runs r
    WHERE r.org_id = OLD.org_id AND r.workspace_id = OLD.workspace_id AND r.table_id = OLD.id;
    RETURN NULL;
END
$fn$;
REVOKE EXECUTE ON FUNCTION objects_maintenance_runs() FROM PUBLIC;
CREATE TRIGGER objects_maintenance_runs_deleted AFTER DELETE ON objects
    FOR EACH ROW WHEN (OLD.kind = 'table')
    EXECUTE FUNCTION objects_maintenance_runs();
