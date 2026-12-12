-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv authors
-- "Recently deleted" (`GET /api/v1/w/{ws}/dropped`) and the engine's `SHOW ... DROPPED` show who dropped each row,
-- newest drop first. A drop stamps `deleted_by` with `deleted_at` (one value for a whole `CASCADE` tree, as
-- `deleted_at`); an `UNDROP` clears both. Rows dropped before this migration keep `deleted_by` null (the list answers
-- `dropped_by: null`).
--
-- `objects.purge_requested_at` marks a row a `:purge` expired before its period ended. The purge safety stop
-- (`storage.md` section 6.3) counts such rows per workspace, apart from the rows whose period ended, so one
-- workspace's purge never holds the timed run of every other.
--
-- The checks are added NOT VALID, so this lock is held only for the catalog change: existing rows have null in the
-- new columns and are validated by 20261212110100 under a lock that lets reads and writes go on. New writes are
-- checked from here on. The indexes of the list are built CONCURRENTLY by 20261212110200 to 20261212110400.
SET lock_timeout = '5s';

ALTER TABLE catalogs
    ADD COLUMN deleted_by uuid,
    ADD CONSTRAINT catalogs_deleted_by_dropped CHECK (deleted_by IS NULL OR deleted_at IS NOT NULL) NOT VALID;
ALTER TABLE schemas
    ADD COLUMN deleted_by uuid,
    ADD CONSTRAINT schemas_deleted_by_dropped CHECK (deleted_by IS NULL OR deleted_at IS NOT NULL) NOT VALID;
ALTER TABLE objects
    ADD COLUMN deleted_by uuid,
    ADD COLUMN purge_requested_at timestamptz,
    ADD CONSTRAINT objects_deleted_by_dropped CHECK (deleted_by IS NULL OR deleted_at IS NOT NULL) NOT VALID,
    ADD CONSTRAINT objects_purge_requested_dropped
        CHECK (purge_requested_at IS NULL OR deleted_at IS NOT NULL) NOT VALID;
