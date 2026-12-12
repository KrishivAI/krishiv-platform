-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv authors
-- Validates the checks 20261212110000 added NOT VALID. VALIDATE CONSTRAINT takes a SHARE UPDATE EXCLUSIVE lock, so the
-- scans run while the previous version reads and writes.
SET lock_timeout = '5s';

ALTER TABLE catalogs VALIDATE CONSTRAINT catalogs_deleted_by_dropped;
ALTER TABLE schemas VALIDATE CONSTRAINT schemas_deleted_by_dropped;
ALTER TABLE objects VALIDATE CONSTRAINT objects_deleted_by_dropped;
ALTER TABLE objects VALIDATE CONSTRAINT objects_purge_requested_dropped;
