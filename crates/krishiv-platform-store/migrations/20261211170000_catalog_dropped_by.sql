-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv authors
-- 0.2 bundle C1 (UNDROP, journey J17): "Recently deleted" (`GET /api/v1/w/{ws}/dropped`) and the engine's
-- `SHOW ... DROPPED` (UNDROP-SQL1) show who dropped each row, newest drop first. A drop stamps `deleted_by` with
-- `deleted_at` (one value for a whole `CASCADE` tree, as `deleted_at`); an `UNDROP` clears both. Rows dropped before
-- this migration keep `deleted_by` null (the list answers `dropped_by: null`). Nullable columns and partial indexes
-- only: no rewrite, no backfill.
SET lock_timeout = '5s';

ALTER TABLE catalogs ADD COLUMN deleted_by uuid;
ALTER TABLE schemas ADD COLUMN deleted_by uuid;
ALTER TABLE objects ADD COLUMN deleted_by uuid;

ALTER TABLE catalogs ADD CONSTRAINT catalogs_deleted_by_dropped CHECK (deleted_by IS NULL OR deleted_at IS NOT NULL);
ALTER TABLE schemas ADD CONSTRAINT schemas_deleted_by_dropped CHECK (deleted_by IS NULL OR deleted_at IS NOT NULL);
ALTER TABLE objects ADD CONSTRAINT objects_deleted_by_dropped CHECK (deleted_by IS NULL OR deleted_at IS NOT NULL);

-- The list's order (TA4.3): newest drop first, then id, per workspace.
CREATE INDEX catalogs_dropped ON catalogs (org_id, workspace_id, deleted_at DESC, id) WHERE deleted_at IS NOT NULL;
CREATE INDEX schemas_dropped ON schemas (org_id, workspace_id, deleted_at DESC, id) WHERE deleted_at IS NOT NULL;
CREATE INDEX objects_dropped ON objects (org_id, workspace_id, deleted_at DESC, id) WHERE deleted_at IS NOT NULL;
