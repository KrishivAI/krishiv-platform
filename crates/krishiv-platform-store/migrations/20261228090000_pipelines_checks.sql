-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
--
-- PL-4a: checks that warn. A run that has ended has its datasets' checks counted afterwards, and `updates.checks_state`
-- says whether that is still to do.
SET lock_timeout = '5s';

ALTER TABLE updates ADD COLUMN checks_state text;

-- The table that publishing gave each dataset, so that its checks can be counted over it.
CREATE TABLE pipeline_tables (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    pipeline_id uuid NOT NULL,
    dataset_name text NOT NULL,
    table_id uuid NOT NULL,
    PRIMARY KEY (org_id, workspace_id, pipeline_id, dataset_name),
    FOREIGN KEY (org_id, workspace_id, pipeline_id) REFERENCES pipelines (org_id, workspace_id, id) ON DELETE CASCADE
);
SELECT tenancy_apply('pipeline_tables', 'workspace');

CREATE TABLE check_results (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    update_id uuid NOT NULL,
    dataset_name text NOT NULL,
    check_name text NOT NULL,
    action text NOT NULL,
    -- `table`: the rows of the whole table. `run`: the rows this run wrote.
    scope text NOT NULL,
    -- Both absent exactly when the check was not measured, and then `reason` says why.
    passed bigint,
    failed bigint,
    reason text,
    table_version bigint,
    measured_at timestamptz,
    PRIMARY KEY (org_id, workspace_id, update_id, dataset_name, check_name),
    FOREIGN KEY (org_id, workspace_id, update_id) REFERENCES updates (org_id, workspace_id, id) ON DELETE CASCADE
);
SELECT tenancy_apply('check_results', 'workspace');

-- The platform counts through the statement service, as an origin of its own. Such a statement only reads, and one
-- that finds no running compute is not run.
ALTER TABLE console_statements
    DROP CONSTRAINT console_statements_origin_check,
    ADD CONSTRAINT console_statements_origin_check CHECK (origin IN ('console', 'mcp', 'load', 'lineage', 'check')),
    DROP CONSTRAINT console_statements_mcp_reads,
    ADD CONSTRAINT console_statements_mcp_reads CHECK (NOT writes OR origin NOT IN ('mcp', 'lineage', 'check')),
    DROP CONSTRAINT console_statements_not_started,
    ADD CONSTRAINT console_statements_not_started
        CHECK (state <> 'not_started' OR origin IN ('mcp', 'lineage', 'check'));
