-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
-- Notebooks: a person's session for a notebook file, the session's kernels, who is editing a file, and the last
-- snapshot of its outputs. No table holds code, an output or any other content of a notebook.
--
-- The files, the computes and the persons belong to other modules: their ids are kept without a foreign key, and a
-- query reads them in the same workspace.
--
-- Lock order, everywhere: the person's session lock (an advisory one), the session's row, the kernel's row; the
-- presence row, then the file's write handles. Nothing holds locks of both groups.
SET lock_timeout = '5s';

-- A person's session for one notebook. An ended one is kept for a day, so that its page learns why it is gone.
CREATE TABLE notebook_sessions (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    id uuid NOT NULL,
    person_id uuid NOT NULL,
    file_id uuid NOT NULL,
    compute_id uuid NOT NULL,
    next_kernel_no integer NOT NULL DEFAULT 1 CHECK (next_kernel_no > 0),
    last_used_at timestamptz NOT NULL DEFAULT now(),
    ended_at timestamptz,
    created_at timestamptz NOT NULL DEFAULT now(),
    version bigint NOT NULL DEFAULT 1 CHECK (version > 0),
    PRIMARY KEY (org_id, workspace_id, id),
    FOREIGN KEY (org_id, workspace_id) REFERENCES workspaces (org_id, id)
);
CREATE UNIQUE INDEX notebook_sessions_live ON notebook_sessions (org_id, workspace_id, person_id, file_id)
    WHERE ended_at IS NULL;
CREATE INDEX notebook_sessions_idle ON notebook_sessions (last_used_at) WHERE ended_at IS NULL;
CREATE INDEX notebook_sessions_ended ON notebook_sessions (ended_at) WHERE ended_at IS NOT NULL;
-- Housekeeping finds the workspaces with something to end or delete, across organizations; it changes the rows inside
-- each workspace. So its role reads these columns only, here and for the kernels.
SELECT tenancy_apply('notebook_sessions', 'workspace',
                     xorg_select => ARRAY['org_id', 'workspace_id', 'id', 'last_used_at', 'ended_at']);

-- A kernel of a session. It outlives its session (30 days after it stopped), so it names the file and the person
-- itself and has no foreign key to the session. `version` is also the number of its last event.
CREATE TABLE notebook_kernels (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    id uuid NOT NULL,
    session_id uuid NOT NULL,
    file_id uuid NOT NULL,
    person_id uuid NOT NULL,
    language text NOT NULL CHECK (language ~ '^[a-z][a-z0-9_]{0,62}$'),
    kernel_no integer NOT NULL CHECK (kernel_no > 0),
    sandbox_id uuid,
    lockfile_hash bytea CHECK (octet_length(lockfile_hash) = 32),
    state text NOT NULL DEFAULT 'starting' CHECK (state IN ('starting', 'ready', 'restarting', 'stopped')),
    stage text CHECK (stage IN ('queued', 'sandbox', 'environment', 'kernel', 'session')),
    reason text CHECK (reason IN ('user', 'idle', 'lifetime', 'admin', 'crash')),
    outputs_lost boolean NOT NULL DEFAULT false,
    stops_at timestamptz,
    stop_reason text CHECK (stop_reason IN ('idle', 'lifetime')),
    since timestamptz NOT NULL DEFAULT now(),
    created_at timestamptz NOT NULL DEFAULT now(),
    version bigint NOT NULL DEFAULT 1 CHECK (version > 0),
    PRIMARY KEY (org_id, workspace_id, id),
    UNIQUE (org_id, workspace_id, session_id, kernel_no),
    FOREIGN KEY (org_id, workspace_id) REFERENCES workspaces (org_id, id),
    CHECK (stage IS NULL OR state = 'starting'),
    CHECK ((reason IS NOT NULL) = (state = 'stopped')),
    CHECK ((stops_at IS NULL) = (stop_reason IS NULL)),
    CHECK (stops_at IS NULL OR state <> 'stopped')
);
CREATE UNIQUE INDEX notebook_kernels_live ON notebook_kernels (org_id, workspace_id, session_id, language)
    WHERE state <> 'stopped';
CREATE INDEX notebook_kernels_person ON notebook_kernels (org_id, workspace_id, person_id) WHERE state <> 'stopped';
CREATE INDEX notebook_kernels_stopped ON notebook_kernels (since) WHERE state = 'stopped';
SELECT tenancy_apply('notebook_kernels', 'workspace',
                     xorg_select => ARRAY['org_id', 'workspace_id', 'session_id', 'state', 'since']);

-- Who is editing a file. The row stays when nobody is, because `generation` never goes back: it goes up each time
-- the editing is given to somebody, and a save of an older generation is refused.
CREATE TABLE notebook_presence (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    file_id uuid NOT NULL,
    generation bigint NOT NULL DEFAULT 0 CHECK (generation >= 0),
    holder_id uuid,
    since timestamptz,
    renewed_at timestamptz,
    state text NOT NULL DEFAULT 'editing' CHECK (state IN ('editing', 'handing_over')),
    taker_id uuid,
    taken_over_at timestamptz,
    -- The write handle of the holder's last save: only one that was cut during a take over.
    last_save_handle_id uuid,
    PRIMARY KEY (org_id, workspace_id, file_id),
    FOREIGN KEY (org_id, workspace_id) REFERENCES workspaces (org_id, id),
    CHECK ((holder_id IS NULL) = (since IS NULL) AND (holder_id IS NULL) = (renewed_at IS NULL)),
    CHECK ((state = 'handing_over') = (taker_id IS NOT NULL) AND (taker_id IS NULL) = (taken_over_at IS NULL)),
    CHECK (taker_id IS NULL OR (holder_id IS NOT NULL AND holder_id <> taker_id)),
    CHECK (last_save_handle_id IS NULL OR state = 'handing_over')
);
SELECT tenancy_apply('notebook_presence', 'workspace');

-- The object with the last snapshot of a file's outputs, and the file's version it belongs to.
CREATE TABLE notebook_snapshots (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    file_id uuid NOT NULL,
    object text NOT NULL CHECK (octet_length(object) BETWEEN 1 AND 1024),
    file_version uuid NOT NULL,
    written_by uuid NOT NULL,
    written_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (org_id, workspace_id, file_id),
    FOREIGN KEY (org_id, workspace_id) REFERENCES workspaces (org_id, id)
);
SELECT tenancy_apply('notebook_snapshots', 'workspace');
