-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv authors
-- CM-T11 slice 1d ("The `default` compute"): the workspace's MCP compute. Setup's redeem transaction makes the
-- compute `default` in the workspace `default` and names it here in the same transaction.
-- `workspace_agent_settings` has more columns (the limit defaults, `mcp_enabled`, `mcp_data_tools`...); they come
-- with the work items that write them. One row per workspace, absent until something sets a column.
--
-- A deleted compute clears the column: the compute's delete (a soft delete, `deleted_at`) clears it in its own
-- transaction, and the key clears it when the row itself is removed. The MCP then answers
-- `KRISHIV_MCP_NO_COMPUTE` until an admin names another.
SET lock_timeout = '5s';

CREATE TABLE workspace_agent_settings (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    default_mcp_compute_id uuid,
    version bigint NOT NULL DEFAULT 1,
    set_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (org_id, workspace_id),
    FOREIGN KEY (org_id, workspace_id) REFERENCES workspaces (org_id, id),
    FOREIGN KEY (org_id, workspace_id, default_mcp_compute_id) REFERENCES computes (org_id, workspace_id, id)
        ON DELETE SET NULL (default_mcp_compute_id)
);
SELECT tenancy_apply('workspace_agent_settings', 'workspace');
