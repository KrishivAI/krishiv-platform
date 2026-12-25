-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
-- Deploys of pipelines (design/platform-0.3-pipelines.md section 5.1) and what each dataset reads
-- (design/platform-0.3-mv-streaming-tables.md section 5).
--
-- A deploy is a `pending` version that goes through five steps. `deploy_id` names it to the engine and
-- `deploy_step` is the last step that is known to be done, so that the sweeper continues from there. `step_error` is
-- why it stands still: the deploy is in the engine, but its sources or its tables were refused, and someone must decide.

SET lock_timeout = '5s';

ALTER TABLE pipeline_versions
    ADD COLUMN deploy_id uuid,
    ADD COLUMN deploy_step smallint NOT NULL DEFAULT 0 CHECK (deploy_step BETWEEN 0 AND 5),
    ADD COLUMN deployed_by uuid,
    ADD COLUMN deploy_started_at timestamptz,
    ADD COLUMN deploy_ended_at timestamptz,
    -- {class, message}, as the caller was told: never a hidden dataset's name.
    ADD COLUMN step_error jsonb CHECK (step_error IS NULL OR jsonb_typeof(step_error) = 'object');
CREATE UNIQUE INDEX pipeline_versions_deploy ON pipeline_versions (org_id, workspace_id, deploy_id)
    WHERE deploy_id IS NOT NULL;

-- One row for each source a dataset's data came from, through every level of views and datasets. The rows belong to
-- the target table: they outlive the dataset and the pipeline, until the table is dropped. A deploy only adds rows; a
-- source it no longer reads gets `retired_at` once a run has used it, and is removed when none has.
CREATE TABLE dataset_sources (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    id uuid NOT NULL,
    pipeline_id uuid NOT NULL,
    dataset_id uuid NOT NULL,
    dataset_name text NOT NULL,
    -- Absent until the target's table exists.
    target_table_id uuid,
    -- Absent for a source outside the catalog.
    source_table_id uuid,
    source_name text NOT NULL,
    -- The canonical address, of a table its location; absent where a source has none (a topic of a connection).
    source_path text,
    version integer NOT NULL,
    policy_version bigint NOT NULL DEFAULT 0,
    -- Set when a run first got a credential for the source.
    first_run_at timestamptz,
    retired_at timestamptz,
    overwritten_by uuid,
    created_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (org_id, workspace_id, id),
    FOREIGN KEY (org_id, workspace_id) REFERENCES workspaces (org_id, id)
);
CREATE UNIQUE INDEX dataset_sources_counted ON dataset_sources
    (org_id, workspace_id, dataset_id, source_name, COALESCE(source_path, '')) WHERE retired_at IS NULL;
CREATE INDEX dataset_sources_table ON dataset_sources (org_id, source_table_id) WHERE source_table_id IS NOT NULL;
CREATE INDEX dataset_sources_path ON dataset_sources (org_id, source_path text_pattern_ops)
    WHERE source_path IS NOT NULL;
CREATE INDEX dataset_sources_target ON dataset_sources (org_id, workspace_id, target_table_id);
CREATE INDEX dataset_sources_pipeline ON dataset_sources (org_id, workspace_id, pipeline_id);
SELECT tenancy_apply('dataset_sources', 'workspace');
