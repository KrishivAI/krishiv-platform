-- no-transaction
-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv authors
-- CT-T5: the file versions the copy loop has yet to run, over every organization. Almost every version is out of
-- `pending` within seconds, so the index stays small.
--
-- Built CONCURRENTLY, so this file is `-- no-transaction` (which must be its first line) and holds this one
-- statement. A build that fails leaves an INVALID index of this name: `DROP INDEX CONCURRENTLY
-- file_versions_pending_idx` and migrate again.
CREATE INDEX CONCURRENTLY file_versions_pending_idx
    ON file_versions (created_at, file_id)
    WHERE state = 'pending';
