-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
--
-- Pipelines: their runs, what each run did to each dataset, and the events of a run.
--
-- One run here is what the API calls an update. A run of the Jobs module carries it: `job_run_id` names that run, whose one
-- task starts the engine's run and follows it. States, methods and sources are open text without a CHECK: a rolling
-- upgrade, or a newer engine, writes a word the older program does not know.

SET lock_timeout = '5s';

-- The connection that a source of another system is read through; its lineage names it.
ALTER TABLE dataset_sources ADD COLUMN connection_id uuid;

CREATE TABLE updates (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    id uuid NOT NULL,
    pipeline_id uuid NOT NULL,
    -- The version that the run started with: absent until it starts.
    pipeline_version_id uuid,
    -- The run of the Jobs module. No foreign key: the history of jobs is trimmed on its own.
    job_run_id uuid NOT NULL,
    -- `queued`, `waiting`, `initializing`, `resolving`, `running`, `completed`, `failed` or `cancelled`.
    state text NOT NULL DEFAULT 'queued',
    -- Why it waits, such as `compute_unreachable`.
    wait_reason text,
    trigger_kind text NOT NULL,
    -- The caller, and the owner of the pipeline in the engine, whose rights the run uses: absent until it starts.
    requested_by uuid NOT NULL,
    run_as text,
    -- What was asked for, and what is sent to the engine: the datasets that read a chosen one are added to it. An empty
    -- array is every dataset.
    requested_datasets text[] NOT NULL DEFAULT '{}',
    include_downstream boolean NOT NULL DEFAULT false,
    selected_datasets text[] NOT NULL DEFAULT '{}',
    full_refresh text[] NOT NULL DEFAULT '{}',
    reason text,
    -- The engine starts one run for one `request_id`, so a start whose answer was lost can be asked for again.
    request_id uuid NOT NULL,
    engine_run_id text,
    compute_id uuid,
    compute_generation bigint,
    -- Whether the engine itself held the run to the sources that the platform allowed.
    st_e5_enforced boolean NOT NULL DEFAULT false,
    -- The names that the run read and the version of each view among them: an array of {name, view_id, view_version}.
    used_names jsonb NOT NULL DEFAULT '[]' CHECK (jsonb_typeof(used_names) = 'array'),
    -- What the run read, as it was found when the run started; its lineage names these.
    sources jsonb NOT NULL DEFAULT '[]' CHECK (jsonb_typeof(sources) = 'array'),
    -- Set once a name that the run read means something else: its results are not taken, and it starts again.
    stale_since timestamptz,
    cancel_requested_at timestamptz,
    error_class text,
    error_message text,
    queued_at timestamptz NOT NULL DEFAULT now(),
    started_at timestamptz,
    ended_at timestamptz,
    -- When the engine's run was known to be over: by its final state, or because its compute had stopped. `ended_at`
    -- alone does not say so, and no other run starts before.
    settled_at timestamptz,
    PRIMARY KEY (org_id, workspace_id, id),
    FOREIGN KEY (org_id, workspace_id, pipeline_id) REFERENCES pipelines (org_id, workspace_id, id) ON DELETE CASCADE
);
-- One run at work and one that waits behind it: a further trigger joins the one that waits.
CREATE UNIQUE INDEX updates_active ON updates (org_id, workspace_id, pipeline_id)
    WHERE state IN ('initializing', 'resolving', 'running');
CREATE UNIQUE INDEX updates_next ON updates (org_id, workspace_id, pipeline_id)
    WHERE state IN ('queued', 'waiting');
-- A run that may still be at work in the engine.
CREATE INDEX updates_unsettled ON updates (org_id, workspace_id, pipeline_id)
    WHERE engine_run_id IS NOT NULL AND settled_at IS NULL;
CREATE UNIQUE INDEX updates_job_run ON updates (org_id, workspace_id, job_run_id);
CREATE INDEX updates_newest ON updates (org_id, workspace_id, pipeline_id, queued_at DESC, id DESC);
SELECT tenancy_apply('updates', 'workspace');

CREATE TABLE table_refreshes (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    update_id uuid NOT NULL,
    dataset_name text NOT NULL,
    -- As in `dataset_sources`: absent for a dataset that reads no table.
    dataset_id uuid,
    -- `queued`, `running`, `completed`, `failed`, `skipped`, `cancelled`, `not_selected`, or the engine's own word.
    state text NOT NULL,
    -- The engine's id of this refresh, unique within one generation of its compute.
    refresh_id text,
    -- How the rows were made, such as `incremental` or `full`, and why: absent where the engine does not say.
    method text,
    reason text,
    reason_text text,
    error_class text,
    started_at timestamptz,
    committed_at timestamptz,
    ended_at timestamptz,
    -- Whether the lineage of its first commit in this run is written.
    lineage_recorded boolean NOT NULL DEFAULT false,
    PRIMARY KEY (org_id, workspace_id, update_id, dataset_name),
    FOREIGN KEY (org_id, workspace_id, update_id) REFERENCES updates (org_id, workspace_id, id) ON DELETE CASCADE
);
SELECT tenancy_apply('table_refreshes', 'workspace');

CREATE TABLE pipeline_events (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    update_id uuid NOT NULL,
    seq bigint NOT NULL,
    at timestamptz NOT NULL DEFAULT clock_timestamp(),
    kind text NOT NULL,
    -- `platform` or `engine`.
    source text NOT NULL,
    dataset_name text,
    detail jsonb NOT NULL DEFAULT '{}' CHECK (jsonb_typeof(detail) = 'object'),
    PRIMARY KEY (org_id, workspace_id, update_id, seq),
    FOREIGN KEY (org_id, workspace_id, update_id) REFERENCES updates (org_id, workspace_id, id) ON DELETE CASCADE
);
-- The trim of old events, over every organization.
CREATE INDEX pipeline_events_at ON pipeline_events (at);
SELECT tenancy_apply('pipeline_events', 'workspace');
