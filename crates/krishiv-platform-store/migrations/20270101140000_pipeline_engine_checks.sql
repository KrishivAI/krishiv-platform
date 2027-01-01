-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI

-- What the last check of a pipeline's deployed version on an engine version found. While it says `needs_decision`, no
-- run of that version starts on that engine. A deploy makes another version, so the row stops applying by itself.
SET lock_timeout = '5s';

CREATE TABLE pipeline_engine_checks (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    pipeline_id uuid NOT NULL,
    -- The version of the pipeline that was live at the check.
    version_id uuid NOT NULL,
    -- The version of the engine, as its member reports it.
    engine_version text NOT NULL,
    -- A check that gave no answer leaves no row, and never replaces one.
    -- `unchanged`, `needs_decision` or `refused`.
    outcome text NOT NULL,
    checked_at timestamptz NOT NULL DEFAULT now(),
    -- One row for each engine: the check of a new engine says nothing about the one that still serves.
    PRIMARY KEY (org_id, workspace_id, pipeline_id, engine_version),
    FOREIGN KEY (org_id, workspace_id, pipeline_id) REFERENCES pipelines (org_id, workspace_id, id) ON DELETE CASCADE
);

SELECT tenancy_apply('pipeline_engine_checks', 'workspace');
