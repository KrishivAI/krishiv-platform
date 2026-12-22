-- no-transaction
-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv authors
-- CT-T5: whether a handle's version is still to be copied, as the staging sweep asks for each object it finds
-- (catalog.md section 5.4.2). Almost every version is out of `pending` within seconds, so the index stays small.
--
-- Built CONCURRENTLY, so this file is `-- no-transaction` (which must be its first line) and holds this one
-- statement. A build that fails leaves an INVALID index of this name: `DROP INDEX CONCURRENTLY
-- file_versions_pending_handle_idx` and migrate again.
CREATE INDEX CONCURRENTLY file_versions_pending_handle_idx
    ON file_versions (org_id, workspace_id, handle_id)
    WHERE state = 'pending';
