-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
--
-- Pipelines: the datasets themselves (materialized views and streaming tables), the run that holds each, and daily use.
--
-- Kinds, states and methods are open text without a CHECK: a rolling upgrade, or a newer engine, writes a word an older
-- program does not know. A pipeline that was deployed before this migration gets its rows at its next deploy or run.

SET lock_timeout = '5s';

CREATE TABLE pipeline_datasets (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    -- The same id as `dataset_sources.dataset_id`. It stays when a dataset is removed and comes back.
    id uuid NOT NULL,
    pipeline_id uuid NOT NULL,
    name text NOT NULL,
    kind text NOT NULL,
    -- The dataset's table in the catalog: absent until it exists, and always absent for a temporary view.
    table_id uuid,
    -- What the last run that said anything about the dataset said: absent until one did.
    state text,
    -- When the platform last saw that state. A page shows it: a stopped compute gives no newer answer.
    state_seen_at timestamptz,
    -- The last refresh that committed. Absent: never filled, or emptied by a full refresh that has not succeeded.
    last_good_refresh_at timestamptz,
    last_method text,
    -- Why access rules on a source stop refreshes: a list with, for each, the source, the policy, since when, and who
    -- released it and when.
    policy_block jsonb NOT NULL DEFAULT '[]' CHECK (jsonb_typeof(policy_block) = 'array'),
    created_at timestamptz NOT NULL DEFAULT now(),
    -- Set when a deployed version no longer has the dataset.
    retired_at timestamptz,
    PRIMARY KEY (org_id, workspace_id, id),
    FOREIGN KEY (org_id, workspace_id, pipeline_id) REFERENCES pipelines (org_id, workspace_id, id) ON DELETE CASCADE
);
CREATE UNIQUE INDEX pipeline_datasets_name ON pipeline_datasets (org_id, workspace_id, pipeline_id, name);
CREATE INDEX pipeline_datasets_table ON pipeline_datasets (org_id, workspace_id, table_id) WHERE table_id IS NOT NULL;
SELECT tenancy_apply('pipeline_datasets', 'workspace');

-- The run that holds a dataset, whatever compute it is on: one at a time. The row goes when the run is settled.
CREATE TABLE dataset_holds (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    dataset_id uuid NOT NULL,
    update_id uuid NOT NULL,
    held_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (org_id, workspace_id, dataset_id),
    FOREIGN KEY (org_id, workspace_id, dataset_id)
        REFERENCES pipeline_datasets (org_id, workspace_id, id) ON DELETE CASCADE,
    FOREIGN KEY (org_id, workspace_id, update_id) REFERENCES updates (org_id, workspace_id, id) ON DELETE CASCADE
);
CREATE INDEX dataset_holds_update ON dataset_holds (org_id, workspace_id, update_id);
SELECT tenancy_apply('dataset_holds', 'workspace');

CREATE TABLE dataset_usage_daily (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    dataset_id uuid NOT NULL,
    -- A day in UTC.
    day date NOT NULL,
    -- Processor time of the queries of the day that wrote the dataset's table. Absent: not known, because no query of
    -- the day recorded which tables it wrote. Never 0 for that.
    refresh_compute_ms bigint CHECK (refresh_compute_ms >= 0),
    -- Queries that read the dataset's table, without its own refreshes. Absent: not known, because no query of the day
    -- recorded which tables it read. Never 0 for that.
    reads bigint CHECK (reads >= 0),
    last_read_at timestamptz,
    PRIMARY KEY (org_id, workspace_id, dataset_id, day),
    FOREIGN KEY (org_id, workspace_id, dataset_id)
        REFERENCES pipeline_datasets (org_id, workspace_id, id) ON DELETE CASCADE
);
SELECT tenancy_apply('dataset_usage_daily', 'workspace');
