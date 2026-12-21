-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
-- Job computes (computes specification 6.4): the run a compute of kind `job` was made for. No foreign key: the
-- compute outlives a removed run until the Sweeper removes it.
SET lock_timeout = '5s';

ALTER TABLE computes ADD COLUMN job_run_id uuid;

-- One live compute per run.
CREATE UNIQUE INDEX computes_live_job_run ON computes (org_id, workspace_id, job_run_id)
    WHERE deleted_at IS NULL AND job_run_id IS NOT NULL;
