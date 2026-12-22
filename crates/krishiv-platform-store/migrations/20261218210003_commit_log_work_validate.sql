-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv authors
-- Validates the checks 20261218210002 added NOT VALID. VALIDATE CONSTRAINT takes a SHARE UPDATE EXCLUSIVE lock, so the
-- scans run while commits read and write the log.
SET lock_timeout = '5s';

ALTER TABLE commit_log VALIDATE CONSTRAINT commit_log_work_name;
ALTER TABLE commit_log VALIDATE CONSTRAINT commit_log_one_committer;
