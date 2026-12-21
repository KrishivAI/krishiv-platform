-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
--
-- jobs_query_live (CO-1 piece 6b): the row that the platform
-- writes for a job's statement before the submit is ended by the jobs Sweeper when no engine event ever reached it.

SET lock_timeout = '5s';

-- The Sweeper's search over every organization: the rows no engine event has changed. `seq` -1 is only ever the
-- platform's, and the first event of a query raises it.
CREATE INDEX query_live_unseen ON query_live (org_id, workspace_id, session_id) WHERE seq = -1;
-- The attempt of such a row, by the session that the row names as text.
CREATE INDEX task_attempts_session ON task_attempts (org_id, workspace_id, (engine_session_id::text))
    WHERE engine_session_id IS NOT NULL;
