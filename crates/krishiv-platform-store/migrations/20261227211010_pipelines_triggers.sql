-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI

-- What starts the runs of a pipeline besides a person.
SET lock_timeout = '5s';

CREATE TABLE pipeline_triggers (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    id uuid NOT NULL,
    pipeline_id uuid NOT NULL,
    -- `cron` or `target_lag`. More words may come.
    kind text NOT NULL,
    -- `cron`: {expression, time_zone}. `target_lag`: {seconds}.
    spec jsonb NOT NULL CHECK (jsonb_typeof(spec) = 'object'),
    -- When a `cron` starts a run next; absent for one that no date matches any more or whose schedule can no
    -- longer be read, and for the other kinds.
    next_fire_at timestamptz,
    -- Why it could not start a run the last time that it was due; absent once it could.
    last_error text,
    created_by uuid NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (org_id, workspace_id, id),
    FOREIGN KEY (org_id, workspace_id, pipeline_id) REFERENCES pipelines (org_id, workspace_id, id) ON DELETE CASCADE
);
CREATE INDEX pipeline_triggers_pipeline ON pipeline_triggers (org_id, workspace_id, pipeline_id, id);
CREATE INDEX pipeline_triggers_due ON pipeline_triggers (next_fire_at) WHERE next_fire_at IS NOT NULL;
SELECT tenancy_apply('pipeline_triggers', 'workspace');

-- Whether a run was asked for every dataset, also when a full refresh that joined it made `requested_datasets` name
-- each of them. A server that does not know the column yet leaves it false, so a reader also takes a run with two empty
-- lists (`requested_datasets` and `full_refresh`) for one of every dataset.
ALTER TABLE updates ADD COLUMN every_dataset boolean NOT NULL DEFAULT false;
