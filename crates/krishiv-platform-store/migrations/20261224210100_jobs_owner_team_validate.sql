-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
-- Validates the constraints that 20261224210000_jobs_owner_team.sql added NOT VALID. VALIDATE CONSTRAINT takes a SHARE
-- UPDATE EXCLUSIVE lock (and a ROW SHARE lock on `principals` for the foreign key), so the scans run while the previous
-- version reads and writes.
SET lock_timeout = '5s';

ALTER TABLE jobs VALIDATE CONSTRAINT jobs_cost_tags_object;
ALTER TABLE jobs VALIDATE CONSTRAINT jobs_owner_team_fk;
ALTER TABLE runs VALIDATE CONSTRAINT runs_cost_tags_object;
