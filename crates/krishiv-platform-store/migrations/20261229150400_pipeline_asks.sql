-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI

-- Every time that the engine is asked to start the run of a pipeline. The ask is stored before the engine is called, so
-- that a run whose answer was lost is still looked for, and no second one starts beside it.
SET lock_timeout = '5s';

-- The token of the last ask. The engine lets only the highest token write, so it never falls, whatever happens to the
-- pipeline.
ALTER TABLE pipelines ADD COLUMN update_generation bigint NOT NULL DEFAULT 0;
CREATE FUNCTION pipelines_update_generation()
RETURNS trigger
LANGUAGE plpgsql
SET search_path = pg_catalog, public, pg_temp
AS $fn$
BEGIN
    RAISE EXCEPTION 'the update generation of pipeline % cannot fall from % to %',
        OLD.id, OLD.update_generation, NEW.update_generation
        USING ERRCODE = 'check_violation';
END
$fn$;
REVOKE EXECUTE ON FUNCTION pipelines_update_generation() FROM PUBLIC;
CREATE TRIGGER pipelines_update_generation BEFORE UPDATE ON pipelines
    FOR EACH ROW WHEN (NEW.update_generation < OLD.update_generation)
    EXECUTE FUNCTION pipelines_update_generation();

-- A run of a continuous pipeline has no run of the Jobs module.
ALTER TABLE updates
    ALTER COLUMN job_run_id DROP NOT NULL,
    -- Why a continuous pipeline began this run, and the run that it takes over from.
    ADD COLUMN cause text,
    ADD COLUMN replaces_update_id uuid;
COMMENT ON COLUMN updates.request_id IS
    'The request of the last ask in update_asks. The engine does not start one run for one request: a start is never asked for again under the same one.';
COMMENT ON COLUMN updates.st_e5_enforced IS
    'Whether the engine itself held the current run to what the platform allowed: the value of the ask that started it.';

CREATE TABLE update_asks (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    pipeline_id uuid NOT NULL,
    update_id uuid NOT NULL,
    request_id uuid NOT NULL,
    -- The value of `pipelines.update_generation` that this ask took.
    token bigint NOT NULL,
    -- Where the engine was asked.
    compute_id uuid NOT NULL,
    compute_generation bigint NOT NULL,
    asked_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    -- `open` and `started` are not closed: a run of this ask may be at work. `ended`, `refused`, `stopped` and `fenced`
    -- are.
    outcome text NOT NULL DEFAULT 'open',
    engine_run_id text,
    st_e5_enforced boolean NOT NULL DEFAULT false,
    -- Whether the writer of the pipeline was not proven when the ask was stored.
    under_mark boolean NOT NULL DEFAULT false,
    -- The token of the ask whose run took the right to write from this one.
    fenced_by bigint,
    closed_at timestamptz,
    PRIMARY KEY (org_id, workspace_id, pipeline_id, token),
    UNIQUE (org_id, workspace_id, request_id),
    FOREIGN KEY (org_id, workspace_id, update_id) REFERENCES updates (org_id, workspace_id, id) ON DELETE CASCADE
);
CREATE INDEX update_asks_update ON update_asks (org_id, workspace_id, update_id, token DESC);
CREATE INDEX update_asks_unclosed ON update_asks (org_id, workspace_id, pipeline_id) WHERE closed_at IS NULL;
SELECT tenancy_apply('update_asks', 'workspace');

-- A run that may still be at work in the engine, also when its start was asked for and never answered.
DROP INDEX updates_unsettled;
CREATE INDEX updates_unsettled ON updates (org_id, workspace_id, pipeline_id)
    WHERE (asked_at IS NOT NULL OR engine_run_id IS NOT NULL) AND settled_at IS NULL;
