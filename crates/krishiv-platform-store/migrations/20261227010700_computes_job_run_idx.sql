-- no-transaction
-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
-- CG6-S: a run's job compute, deleted ones too, for the run's cost.
--
-- Built CONCURRENTLY so writes go on during the build; that cannot run in a transaction, so this file is
-- `-- no-transaction` (sqlx's marker, which must be its first line) and holds this one statement. A build that
-- fails leaves an INVALID index of this name, and the rerun then refuses with "already exists" rather than accept
-- it: `DROP INDEX CONCURRENTLY computes_job_run` and migrate again.
CREATE INDEX CONCURRENTLY computes_job_run
    ON computes (org_id, workspace_id, job_run_id)
    WHERE job_run_id IS NOT NULL;
