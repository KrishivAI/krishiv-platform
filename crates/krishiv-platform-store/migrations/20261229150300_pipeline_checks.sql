-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
--
-- The open checks of pipelines. A check plans a pipeline's files in an engine
-- session of its own, and the engine reads the catalog for it as the principal
-- the session acts as. While a row is here and has not expired, that principal
-- may read the catalog through that member. A check never writes.
--
-- The row is made before the first file is sent and removed when the check
-- ends. One that a stopped program left behind ends at `expires_at`.

SET lock_timeout = '5s';

CREATE TABLE pipeline_checks (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    -- The id of the engine session.
    id uuid NOT NULL,
    -- No foreign key: a member's row may go while its check is still closed.
    member_id uuid NOT NULL,
    principal uuid NOT NULL,
    expires_at timestamptz NOT NULL,
    PRIMARY KEY (org_id, workspace_id, id),
    FOREIGN KEY (org_id, workspace_id) REFERENCES workspaces (org_id, id)
);

SELECT tenancy_apply('pipeline_checks', 'workspace');
