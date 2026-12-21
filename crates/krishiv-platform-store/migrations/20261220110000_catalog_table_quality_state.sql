-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv authors
-- OP2-2b: the state of a table's statistics. Only the mute is here; the freshness and volume pass (OP2-3) adds its
-- columns to this row.
SET lock_timeout = '5s';

-- One row for each table that has been muted: the table is retired, and no alert about its statistics is raised or
-- kept open. Unmuting deletes the row. No key to the table, as `table_commit_stats`.
CREATE TABLE table_quality_state (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    table_id uuid NOT NULL,
    muted_at timestamptz,
    muted_by uuid,
    PRIMARY KEY (org_id, workspace_id, table_id),
    FOREIGN KEY (org_id, workspace_id) REFERENCES workspaces (org_id, id)
);
SELECT tenancy_apply('table_quality_state', 'workspace');
