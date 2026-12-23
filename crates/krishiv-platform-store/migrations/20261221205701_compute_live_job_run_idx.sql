-- no-transaction
-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
-- One live compute per job run.
--
-- Built CONCURRENTLY so writes to `computes` go on during the build (see `catalog_schemas_dropped_idx` for why this
-- file holds one statement). A build that fails leaves an INVALID index of this name, and the rerun then refuses:
-- `DROP INDEX CONCURRENTLY computes_live_job_run` and migrate again.
CREATE UNIQUE INDEX CONCURRENTLY computes_live_job_run
    ON computes (org_id, workspace_id, job_run_id)
    WHERE deleted_at IS NULL AND job_run_id IS NOT NULL;
