-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
-- The engine session a notebook session's SQL cells share, so `USE`, `SET` and temporary views last between cells.
SET lock_timeout = '5s';

-- All NULL until the first cell runs, and set back to NULL when the engine says the session is gone or the notebook
-- moves to another compute. `connect_session_id` is the id the platform chose (a version 8 UUID, which tells a release
-- to drop the operation and keep the session); `connect_server_id` the engine's own,
-- which every later statement names so a session that was restarted is reported and not silently replaced.
ALTER TABLE notebook_sessions
    ADD COLUMN connect_session_id uuid,
    ADD COLUMN connect_server_id text,
    ADD COLUMN connect_member_id uuid,
    ADD COLUMN connect_mode text CHECK (connect_mode IN ('read', 'write')),
    ADD COLUMN connect_position text;
