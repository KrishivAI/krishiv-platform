-- no-transaction
-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv authors
-- The daily check for a branch's ref that no branch holds (`branches::strays`) reads only the tables a branch wrote.
--
-- Built CONCURRENTLY so commits go on during the build; that cannot run in a transaction, so this file is
-- `-- no-transaction` (sqlx's marker, which must be its first line) and holds this one statement. A build that fails
-- leaves an INVALID index of this name, and the rerun then refuses with "already exists" rather than accept it:
-- `DROP INDEX CONCURRENTLY commit_log_branch` and migrate again.
CREATE INDEX CONCURRENTLY commit_log_branch ON commit_log (table_id, branch_id) WHERE branch_id IS NOT NULL;
