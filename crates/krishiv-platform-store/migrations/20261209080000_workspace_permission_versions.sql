-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv authors
-- workspace_permission_versions: the workspace's permission version, raised by one by every change that can
-- change a decision in the workspace (`grant_write` today; a membership end and a role binding later), so a
-- replica's cached decision or a catalog `ETag` (`catalog.md` "loadTable", item 5) taken before the commit is not
-- used after it. No row reads as 0.
--
-- Its own table, not `workspaces.version`: that one is the workspace's own `If-Match` (a rename), which a grant
-- must not move, and a grant write must not wait on the workspace row's lock. The version is also the sequence
-- number of the `workspace_permissions` outbox subject (`grant.changed`), taken while the row is locked.
SET lock_timeout = '5s';

CREATE TABLE workspace_permission_versions (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    version bigint NOT NULL DEFAULT 0 CHECK (version >= 0),
    PRIMARY KEY (org_id, workspace_id),
    FOREIGN KEY (org_id, workspace_id) REFERENCES workspaces (org_id, id)
);
SELECT tenancy_apply('workspace_permission_versions', 'workspace');
