-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
-- Backfills: one run of a job for each step of a time range.
SET lock_timeout = '5s';

-- No foreign key to the job: a backfill of a deleted job stops and stays in the history.
-- Step i runs from start + i steps to start + (i + 1) steps, counted from the start in the time zone each time, so a
-- day step keeps its wall time over a clock change; the last step ends at `end_at`.
-- `skipped` holds the steps that succeeded before and are left out; `next_step` is the next one to start.
CREATE TABLE backfills (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    id uuid NOT NULL,
    job_id uuid NOT NULL,
    job_name text NOT NULL,
    job_version_id uuid NOT NULL,
    actor_principal uuid NOT NULL,
    run_as_principal uuid NOT NULL,
    operation_id uuid NOT NULL,
    state text NOT NULL,
    start_at timestamptz NOT NULL,
    end_at timestamptz NOT NULL,
    step text NOT NULL,
    time_zone text NOT NULL,
    max_concurrency integer NOT NULL,
    skip_succeeded boolean NOT NULL,
    succeeded_steps integer NOT NULL,
    skipped integer[] NOT NULL DEFAULT '{}',
    next_step integer NOT NULL DEFAULT 0,
    parameters jsonb NOT NULL,
    -- A cancel asked for the running runs too.
    force boolean NOT NULL DEFAULT false,
    created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    started_at timestamptz,
    ended_at timestamptz,
    PRIMARY KEY (org_id, workspace_id, id),
    FOREIGN KEY (org_id, workspace_id) REFERENCES workspaces (org_id, id)
);
CREATE INDEX backfills_job ON backfills (org_id, workspace_id, job_id, created_at DESC, id DESC);
CREATE INDEX backfills_open ON backfills (created_at, id) WHERE state IN ('running', 'stopping');
SELECT tenancy_apply('backfills', 'workspace');

ALTER TABLE runs ADD COLUMN backfill_id uuid, ADD COLUMN step_start timestamptz, ADD COLUMN step_end timestamptz;
CREATE INDEX runs_backfill ON runs (org_id, workspace_id, backfill_id, state) WHERE backfill_id IS NOT NULL;
-- A backfill looks up the fires of a job's succeeded runs to tell which steps succeeded.
CREATE INDEX runs_fired ON runs (org_id, workspace_id, job_id, fire_time) WHERE state = 'succeeded';
