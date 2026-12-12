-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv authors
--
-- onboarding_steps (AO1-2): the onboarding state reads a caller's earliest `mcp_token.issue` and
-- `mcp_statement.run` records in a workspace on every page load. This partial index holds only those two actions,
-- so the read is one index probe a step and not a scan of the workspace's records. Not unique: it holds no rule, so
-- the catalog check's lists do not name it. The build holds a SHARE lock on every `audit_records` partition, so
-- audit inserts wait for it; at phase 1's sizes that is short. An install with large audit volumes pre-builds,
-- before upgrading, one index on each existing partition with `CREATE INDEX CONCURRENTLY ... ON <partition>
-- (org_id, workspace_id, principal_id, action, at) WHERE action IN ('mcp_token.issue', 'mcp_statement.run')` (these
-- exact columns and predicate, any name, left unattached). The statement below then attaches each matching
-- partition index instead of building one, so it only writes catalog rows. Do not make a parent index yourself: one
-- named `audit_records_onboarding` fails this migration, and one under another name leaves the partitions attached
-- to it, so this builds a second set.

SET lock_timeout = '5s';

CREATE INDEX audit_records_onboarding ON audit_records (org_id, workspace_id, principal_id, action, at)
    WHERE action IN ('mcp_token.issue', 'mcp_statement.run');
