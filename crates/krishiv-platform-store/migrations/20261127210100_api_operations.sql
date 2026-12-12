-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv authors
-- `operations` (API0-2): a workspace's long work, served at `/api/v1/w/{ws}/operations/{op}`. ; TA4.8; Finished
-- rows are kept 7 days (housekeeping).
SET lock_timeout = '5s';

CREATE TABLE operations (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    id uuid NOT NULL,
    kind text NOT NULL,
    state text NOT NULL DEFAULT 'pending'
        CHECK (state IN ('pending', 'running', 'succeeded', 'failed', 'cancelled')),
    target_type text NOT NULL,
    target_id uuid NOT NULL,
    progress jsonb,
    -- The error object of TA4.6, set only when the operation failed.
    error jsonb,
    result_type text,
    result_id uuid,
    created_by uuid NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    finished_at timestamptz,
    version bigint NOT NULL DEFAULT 1,
    PRIMARY KEY (org_id, workspace_id, id),
    FOREIGN KEY (org_id, workspace_id) REFERENCES workspaces (org_id, id),
    CHECK ((state IN ('succeeded', 'failed', 'cancelled')) = (finished_at IS NOT NULL)),
    CHECK ((state = 'failed') = (error IS NOT NULL)),
    CHECK ((result_type IS NULL) = (result_id IS NULL))
);
SELECT tenancy_apply('operations', 'workspace');
