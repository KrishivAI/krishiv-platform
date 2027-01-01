-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
-- Records ingest looks an engine event's session up here, once per event, to write it onto the row of the job's query.
-- Plain, not concurrent: no release has written the column.
SET lock_timeout = '5s';

CREATE INDEX task_attempts_engine_server_session
    ON task_attempts (org_id, workspace_id, engine_server_session_id)
    WHERE engine_server_session_id IS NOT NULL;
