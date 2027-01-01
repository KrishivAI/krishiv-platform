-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
-- The engine session that the SQL cells of one notebook session share, so the state the engine keeps in a session
-- lasts from one cell to the next.
SET lock_timeout = '5s';

-- `id` is the session id the platform chose (a version 8 UUID, which tells a release to drop the operation and keep the
-- session). `server_id` is the engine's own, which every later statement names, so a session that was replaced is
-- reported and not used. `server_id`, `member_id` and `mode` are NULL until the first cell opened it; `set_position` is
-- the catalog and schema a cell last asked for.
--
-- A row with `let_go_at` takes no more cells. Housekeeping ends its engine session and deletes the row when no
-- statement of it is left. The notebook session and the compute belong to other modules: their ids are kept without a
-- foreign key.
CREATE TABLE notebook_engine_sessions (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    id uuid NOT NULL,
    notebook_session_id uuid NOT NULL,
    person_id uuid NOT NULL,
    compute_id uuid NOT NULL,
    member_id uuid,
    server_id text,
    mode text CHECK (mode IN ('read', 'write')),
    set_position text,
    let_go_at timestamptz,
    created_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (org_id, workspace_id, id),
    FOREIGN KEY (org_id, workspace_id) REFERENCES workspaces (org_id, id),
    CHECK ((server_id IS NULL) = (member_id IS NULL) AND (server_id IS NULL) = (mode IS NULL))
);
CREATE UNIQUE INDEX notebook_engine_sessions_live
    ON notebook_engine_sessions (org_id, workspace_id, notebook_session_id) WHERE let_go_at IS NULL;
-- Housekeeping finds, across organizations, the sessions whose notebook session is over or moved to another compute.
SELECT tenancy_apply('notebook_engine_sessions', 'workspace',
                     xorg_select => ARRAY['org_id', 'workspace_id', 'id', 'notebook_session_id', 'person_id',
                                          'compute_id', 'member_id', 'mode', 'let_go_at']);
GRANT SELECT (compute_id) ON notebook_sessions TO krishiv_platform_xorg;
