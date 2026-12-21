-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
-- The engine's own id of a SQL attempt's session and the member that holds it, stored together before the attempt's
-- first statement: every later call names both, so it reaches that session or none.
SET lock_timeout = '5s';

ALTER TABLE task_attempts
    ADD COLUMN engine_server_session_id text,
    ADD COLUMN engine_member_id uuid,
    -- When a person repaired the run although this attempt's session was not confirmed closed.
    ADD COLUMN close_waived_at timestamptz,
    -- Half a pair would read as none, which means that no statement was sent. Plain: no release has written the columns.
    ADD CONSTRAINT task_attempts_engine_session CHECK ((engine_server_session_id IS NULL) = (engine_member_id IS NULL));
