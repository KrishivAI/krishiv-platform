-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv authors
-- `workspace_settings` (SH1-1); the routes are TN1-1's.
SET lock_timeout = '5s';

-- A workspace's settings, one row a setting (tenancy.md section 5: `run_code`, `kernel_secrets`, internet access).
CREATE TABLE workspace_settings (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    key text NOT NULL,
    value text NOT NULL,
    version bigint NOT NULL DEFAULT 1,
    set_by uuid,
    set_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (org_id, workspace_id, key),
    FOREIGN KEY (org_id, workspace_id) REFERENCES workspaces (org_id, id)
);
SELECT tenancy_apply('workspace_settings', 'workspace');
