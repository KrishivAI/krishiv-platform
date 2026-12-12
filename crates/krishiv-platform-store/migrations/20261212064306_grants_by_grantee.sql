-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv authors
-- The grants of some holders in one workspace (the access read of every row of a principal and its teams in a
-- workspace, `read_workspace`; the Iceberg gate makes it on every request): without this index the read walks every
-- grant row of the workspace (`grants_one` leads with the object, the grantee is its last column).
-- Plain CREATE INDEX: it locks `grants` against writes while it builds, which is short at this release's sizes;
-- a later release that indexes a large table builds CONCURRENTLY outside the migration transaction.
SET lock_timeout = '5s';

CREATE INDEX grants_by_grantee ON grants (org_id, workspace_id, grantee_id);
