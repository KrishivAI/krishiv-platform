-- no-transaction
-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
-- CT-T15g: the open handles of one Git operation, which the marking of a lost operation voids in one statement
-- (catalog.md section 5.4.5).
--
-- Built CONCURRENTLY, so this file is `-- no-transaction` (which must be its first line) and holds this one
-- statement. A build that fails leaves an INVALID index of this name: `DROP INDEX CONCURRENTLY
-- file_write_handles_git_operation` and migrate again.
CREATE INDEX CONCURRENTLY file_write_handles_git_operation
    ON file_write_handles (org_id, workspace_id, git_operation_id)
    WHERE state = 'open' AND git_operation_id IS NOT NULL;
