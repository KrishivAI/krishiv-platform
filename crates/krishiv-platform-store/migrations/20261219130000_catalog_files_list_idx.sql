-- no-transaction
-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv authors
-- CT-T5: a volume's live files in the byte order of their paths, as `GET .../volumes/{vol}/files` pages them.
-- `volume_files_volume` (20261203100000) sorts by the database's locale, which cannot serve that order.
--
-- Built CONCURRENTLY, so this file is `-- no-transaction` (which must be its first line) and holds this one
-- statement. A build that fails leaves an INVALID index of this name: `DROP INDEX CONCURRENTLY
-- volume_files_list_idx` and migrate again.
CREATE INDEX CONCURRENTLY volume_files_list_idx
    ON volume_files (org_id, workspace_id, volume_id, path COLLATE "C")
    WHERE deleted_at IS NULL AND head_object IS NOT NULL;
