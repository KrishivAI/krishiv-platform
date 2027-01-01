-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
-- Validates the constraints that 20270101120000_foreign_reads.sql added NOT VALID. VALIDATE CONSTRAINT takes a SHARE
-- UPDATE EXCLUSIVE lock, so the scans run while the previous version reads and writes.
SET lock_timeout = '5s';

ALTER TABLE connection_tasks VALIDATE CONSTRAINT connection_tasks_kind_check;
ALTER TABLE connection_tasks VALIDATE CONSTRAINT connection_tasks_listing;
ALTER TABLE connection_tasks VALIDATE CONSTRAINT connection_tasks_failure;
ALTER TABLE connection_tasks VALIDATE CONSTRAINT connection_tasks_read;
