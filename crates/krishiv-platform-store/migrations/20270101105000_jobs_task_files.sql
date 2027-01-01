-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI

-- What a job's version was saved with: the SHA-256 of each python task's file at the save, by the task's key. An
-- attempt runs that file only. Null for a version without such a task.
SET lock_timeout = '5s';

ALTER TABLE job_versions ADD COLUMN task_files jsonb;

-- The attempts whose sandbox is not known to have ended. The next run of the job waits for them.
CREATE INDEX task_attempts_open_sandbox_idx ON task_attempts (org_id, workspace_id, run_id)
    WHERE session_closed_at IS NULL AND executor_ref IS NOT NULL AND task_kind IN ('python', 'container');
