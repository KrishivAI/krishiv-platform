-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv authors
-- Jobs core.
--
-- A job is a named definition with immutable versions; a run executes one version; a task attempt is one try of one
-- task inside one repair pass of a run. `job_run_events` is the run's timeline.
--
-- Deleting is hard: a job's versions and triggers go with it; runs and everything under them are history,
-- keep `job_id` and `job_name`, and hold no foreign key to the job. Postgres keeps 30 days of runs (ST11), deleted
-- in batches by the housekeeping loop (a later step of this bundle).
--
-- States, kinds and reasons are open text values with no CHECK: a new value is read by release N and written from
-- N+1, so a constraint here would refuse a value a newer copy writes during a rolling upgrade. The values of
-- this release are the enums of `krishiv-platform-jobs::model`.
--
-- Leases are on the attempt row: `lease_owner` and `lease_epoch` are the fence; every write of an
-- attempt's outcome checks both in the transaction that writes it.
SET lock_timeout = '5s';

CREATE TABLE jobs (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    id uuid NOT NULL,
    name text NOT NULL,
    name_key text NOT NULL,
    current_version_id uuid,
    managed_by text NOT NULL DEFAULT 'console',
    paused boolean NOT NULL DEFAULT false,
    owner_principal uuid NOT NULL,
    run_as_principal uuid NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    created_by uuid NOT NULL,
    version bigint NOT NULL DEFAULT 1,
    PRIMARY KEY (org_id, workspace_id, id),
    FOREIGN KEY (org_id, workspace_id) REFERENCES workspaces (org_id, id),
    UNIQUE (org_id, workspace_id, name_key)
);
SELECT tenancy_apply('jobs', 'workspace');

CREATE TABLE job_versions (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    id uuid NOT NULL,
    job_id uuid NOT NULL,
    number integer NOT NULL,
    definition jsonb NOT NULL,
    definition_hash bytea NOT NULL,
    source text NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    created_by uuid NOT NULL,
    PRIMARY KEY (org_id, workspace_id, id),
    FOREIGN KEY (org_id, workspace_id, job_id) REFERENCES jobs (org_id, workspace_id, id) ON DELETE CASCADE,
    UNIQUE (org_id, workspace_id, job_id, number)
);
SELECT tenancy_apply('job_versions', 'workspace');

-- A job's current version is one of its own. Deferred, so a job and its first version are inserted in one
-- transaction in either order.
ALTER TABLE jobs ADD FOREIGN KEY (org_id, workspace_id, current_version_id)
    REFERENCES job_versions (org_id, workspace_id, id) DEFERRABLE INITIALLY DEFERRED;

-- This schema writes kind `cron` only (`manual` is a run's `trigger_kind`, not a trigger); the later `jobs_triggers` adds the
-- event kinds and their own columns.
CREATE TABLE job_triggers (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    id uuid NOT NULL,
    job_id uuid NOT NULL,
    kind text NOT NULL,
    spec jsonb NOT NULL,
    next_fire_at timestamptz,
    enabled boolean NOT NULL DEFAULT true,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    created_by uuid NOT NULL,
    version bigint NOT NULL DEFAULT 1,
    PRIMARY KEY (org_id, workspace_id, id),
    FOREIGN KEY (org_id, workspace_id, job_id) REFERENCES jobs (org_id, workspace_id, id) ON DELETE CASCADE
);
-- The Trigger loop's search for due fires over every organization.
CREATE INDEX job_triggers_due ON job_triggers (next_fire_at) WHERE enabled AND next_fire_at IS NOT NULL;
SELECT tenancy_apply('job_triggers', 'workspace');

CREATE TABLE runs (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    id uuid NOT NULL,
    job_id uuid NOT NULL,
    job_name text NOT NULL,
    job_version_id uuid NOT NULL,
    state text NOT NULL,
    wait_reason text,
    wait_holder text,
    trigger_kind text NOT NULL,
    trigger_id uuid,
    -- The logical fire time of a cron fire: one run per trigger and fire, so two copies firing the same instant
    -- insert one run.
    fire_time timestamptz,
    cancel_requested_at timestamptz,
    actor_principal uuid,
    run_as_principal uuid NOT NULL,
    parameters jsonb NOT NULL DEFAULT '{}',
    overlap_outcome text,
    skip_reason text,
    priority text NOT NULL DEFAULT 'live',
    compute_rule smallint,
    compute_id uuid,
    idempotency_key text,
    queued_at timestamptz NOT NULL DEFAULT now(),
    started_at timestamptz,
    ended_at timestamptz,
    repair_pass integer NOT NULL DEFAULT 0,
    repair_set text[],
    PRIMARY KEY (org_id, workspace_id, id),
    FOREIGN KEY (org_id, workspace_id) REFERENCES workspaces (org_id, id),
    UNIQUE (org_id, workspace_id, trigger_id, fire_time)
);
-- The run history of a job, newest first.
CREATE INDEX runs_job ON runs (org_id, workspace_id, job_id, queued_at DESC, id DESC);
-- A job's runs that are not over, oldest first: the overlap policies and Dispatch's hold.
CREATE INDEX runs_active ON runs (org_id, workspace_id, job_id, queued_at, id)
    WHERE state IN ('queued', 'waiting', 'running', 'cancelling');
CREATE UNIQUE INDEX runs_idempotency ON runs (org_id, workspace_id, job_id, idempotency_key)
    WHERE idempotency_key IS NOT NULL;
SELECT tenancy_apply('runs', 'workspace');

CREATE TABLE task_attempts (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    run_id uuid NOT NULL,
    task_key text NOT NULL,
    repair_pass integer NOT NULL,
    attempt integer NOT NULL,
    state text NOT NULL,
    wait_reason text,
    task_kind text NOT NULL,
    job_version_id uuid NOT NULL,
    compute_id uuid,
    lease_owner uuid,
    lease_epoch bigint NOT NULL DEFAULT 0,
    lease_expires_at timestamptz,
    engine_session_id uuid,
    session_closed_at timestamptz,
    query_ids text[] NOT NULL DEFAULT '{}',
    statement_index integer,
    executor_ref text,
    error_class text,
    error_message text,
    not_before timestamptz,
    started_at timestamptz,
    ended_at timestamptz,
    PRIMARY KEY (org_id, workspace_id, run_id, task_key, repair_pass, attempt),
    FOREIGN KEY (org_id, workspace_id, run_id) REFERENCES runs (org_id, workspace_id, id) ON DELETE CASCADE
);
-- A workspace's running attempts, which Dispatch counts against its cap.
CREATE INDEX task_attempts_running ON task_attempts (org_id, workspace_id) WHERE state = 'running';
-- The Reaper's search for lapsed leases over every organization (a `waiting` attempt is a retry the Reaper holds).
CREATE INDEX task_attempts_lease ON task_attempts (lease_expires_at) WHERE state IN ('running', 'waiting');
-- Dispatch's search for ready attempts (a retry waits for its backoff in `not_before`).
CREATE INDEX task_attempts_pending ON task_attempts (not_before) WHERE state = 'pending';
SELECT tenancy_apply('task_attempts', 'workspace');

CREATE TABLE task_values (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    run_id uuid NOT NULL,
    task_key text NOT NULL,
    name text NOT NULL,
    value jsonb NOT NULL,
    attempt integer NOT NULL,
    PRIMARY KEY (org_id, workspace_id, run_id, task_key, name),
    FOREIGN KEY (org_id, workspace_id, run_id) REFERENCES runs (org_id, workspace_id, id) ON DELETE CASCADE
);
SELECT tenancy_apply('task_values', 'workspace');

-- `seq` is taken in the transaction that locks the run's row, so it neither repeats nor crosses (TA1.16).
CREATE TABLE job_run_events (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    run_id uuid NOT NULL,
    seq bigint NOT NULL,
    at timestamptz NOT NULL DEFAULT now(),
    kind text NOT NULL,
    detail jsonb NOT NULL DEFAULT '{}',
    PRIMARY KEY (org_id, workspace_id, run_id, seq),
    FOREIGN KEY (org_id, workspace_id, run_id) REFERENCES runs (org_id, workspace_id, id) ON DELETE CASCADE
);
SELECT tenancy_apply('job_run_events', 'workspace');

-- The Trigger loop's writes as the cross-organization role, each under its holder's settings
--. The later loops add their own lines.
GRANT INSERT ON runs, task_attempts, job_run_events TO krishiv_platform_xorg;
GRANT UPDATE (next_fire_at) ON job_triggers TO krishiv_platform_xorg;
-- Overlap `replace`: a run not started ends with its attempts, a running one gets the cancel mark.
GRANT UPDATE (cancel_requested_at, overlap_outcome, state, wait_reason, wait_holder, ended_at) ON runs
    TO krishiv_platform_xorg;
GRANT UPDATE (state, wait_reason, ended_at) ON task_attempts TO krishiv_platform_xorg;
-- Dispatch: the claim (the lease, the compute, the session) and the run that starts with it.
GRANT UPDATE (compute_id, compute_rule, started_at) ON runs TO krishiv_platform_xorg;
GRANT UPDATE (lease_owner, lease_epoch, lease_expires_at, compute_id, engine_session_id, started_at) ON task_attempts
    TO krishiv_platform_xorg;
-- The Reaper: the end of an attempt whose work is gone, and the confirmed close of its engine session.
GRANT UPDATE (error_class, error_message, session_closed_at) ON task_attempts TO krishiv_platform_xorg;
-- The events of those changes use the outbox insert that 20261208174100_records_ingest_end.sql grants this role.
