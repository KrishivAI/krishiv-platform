-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv authors
-- The open organization operations, oldest first: the workspace.create runner reads them every 5 s, and finished
-- rows stay for 7 days (tenancy.md section 6; api.md section 3's aged rows).
SET lock_timeout = '5s';
CREATE INDEX org_operations_open ON org_operations (kind, created_at, id) WHERE state IN ('pending', 'running');
