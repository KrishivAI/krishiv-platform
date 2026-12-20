-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv authors
-- The jobs Sweeper's search, over every organization, for attempts whose engine session is not recorded closed
-- (the jobs specification, section 3). Nearly every session is closed soon after its attempt ends, so the index stays
-- as small as the work in flight.
-- Plain CREATE INDEX: no release has written the table yet.
SET lock_timeout = '5s';

CREATE INDEX task_attempts_session_owed ON task_attempts (org_id, workspace_id, run_id)
    WHERE engine_session_id IS NOT NULL AND session_closed_at IS NULL;
