-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
-- The test plug-in's one table: a workspace's notes.
CREATE TABLE ext_test_notes (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    id uuid NOT NULL,
    text text NOT NULL CHECK (char_length(text) BETWEEN 1 AND 200),
    PRIMARY KEY (org_id, workspace_id, id),
    FOREIGN KEY (org_id, workspace_id) REFERENCES workspaces (org_id, id)
);
SELECT tenancy_apply('ext_test_notes', 'workspace');
