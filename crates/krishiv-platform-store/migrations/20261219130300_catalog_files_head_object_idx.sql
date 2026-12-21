-- no-transaction
-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv authors
-- CT-T5: whether an object of the store is a file's head, as the staging sweep asks for each object it finds
-- (catalog.md section 5.4.2). A hash index: the question is equality only, a key names its organization and
-- workspace itself, and a long key does not fit a B-tree row.
--
-- Built CONCURRENTLY, so this file is `-- no-transaction` (which must be its first line) and holds this one
-- statement. A build that fails leaves an INVALID index of this name: `DROP INDEX CONCURRENTLY
-- volume_files_head_object_idx` and migrate again.
CREATE INDEX CONCURRENTLY volume_files_head_object_idx
    ON volume_files USING hash (head_object)
    WHERE head_object IS NOT NULL;
