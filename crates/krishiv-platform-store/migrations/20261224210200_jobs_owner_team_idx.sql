-- no-transaction
-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
-- The delete of a team counts the jobs that it owns. Built CONCURRENTLY, so jobs are written while it runs; that cannot
-- be in a transaction, and this file holds the one statement. A build that fails leaves an INVALID index and the next
-- run says that it already exists: `DROP INDEX CONCURRENTLY jobs_owner_team`, then migrate again.
CREATE INDEX CONCURRENTLY jobs_owner_team ON jobs (org_id, owner_team_id) WHERE owner_team_id IS NOT NULL;
