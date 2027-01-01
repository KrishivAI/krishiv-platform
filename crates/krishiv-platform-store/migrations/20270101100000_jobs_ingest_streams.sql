-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
--
-- The streams of an ingest task's attempt: one row per stream, written before the stream's statement is sent, with the
-- query id of that statement. A copy that takes the attempt over reads the ids here to watch or cancel the statements.

SET lock_timeout = '5s';

CREATE TABLE ingest_streams (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    run_id uuid NOT NULL,
    task_key text NOT NULL,
    repair_pass integer NOT NULL,
    attempt integer NOT NULL,
    stream text NOT NULL,
    state text NOT NULL,
    query_id uuid NOT NULL,
    rows_written bigint,
    error_class text,
    error_message text,
    PRIMARY KEY (org_id, workspace_id, run_id, task_key, repair_pass, attempt, stream),
    FOREIGN KEY (org_id, workspace_id, run_id, task_key, repair_pass, attempt)
        REFERENCES task_attempts (org_id, workspace_id, run_id, task_key, repair_pass, attempt) ON DELETE CASCADE
);

SELECT tenancy_apply('ingest_streams', 'workspace');
