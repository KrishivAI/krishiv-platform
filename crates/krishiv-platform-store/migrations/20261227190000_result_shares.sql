-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
-- Shared results: a frozen copy of one statement's rows, and the people it is shared with.
SET lock_timeout = '5s';

-- The rows themselves are files in the workspace's hidden volume `__shared_results`; this table never holds a value.
-- `sharer` and `statement_id` have no foreign key: the statement goes an hour after it ran, and an ended share must
-- still be answered as one that has ended when its sharer is gone. An ended share's row stays 90 days.
CREATE TABLE result_shares (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    id uuid NOT NULL,
    sharer uuid NOT NULL,
    statement_id uuid NOT NULL,
    title text NOT NULL CHECK (title <> '' AND length(title) <= 200),
    -- The names and types of the columns, known once the first page is copied. Only the sharer and the listed people
    -- are shown them.
    columns jsonb CHECK (jsonb_typeof(columns) = 'array' AND octet_length(columns::text) <= 4194304),
    format_version integer NOT NULL DEFAULT 1 CHECK (format_version >= 1),
    state text NOT NULL DEFAULT 'copying' CHECK (state IN ('copying', 'ready', 'failed', 'ended')),
    end_reason text CHECK (end_reason <> '' AND length(end_reason) <= 255),
    pages integer NOT NULL DEFAULT 0 CHECK (pages >= 0),
    row_count bigint NOT NULL DEFAULT 0 CHECK (row_count >= 0),
    bytes bigint NOT NULL DEFAULT 0 CHECK (bytes >= 0),
    -- When the statement ran: the rows are as of then.
    ran_at timestamptz,
    created_at timestamptz NOT NULL DEFAULT now(),
    ends_at timestamptz NOT NULL CHECK (ends_at > created_at),
    ended_at timestamptz,
    -- When the sweep removed the files of a failed or ended share.
    files_removed_at timestamptz,
    PRIMARY KEY (org_id, workspace_id, id),
    FOREIGN KEY (org_id, workspace_id) REFERENCES workspaces (org_id, id),
    CHECK ((state IN ('failed', 'ended')) = (end_reason IS NOT NULL)),
    CHECK ((state IN ('failed', 'ended')) = (ended_at IS NOT NULL)),
    CHECK (state <> 'ready' OR columns IS NOT NULL),
    CHECK (files_removed_at IS NULL OR ended_at IS NOT NULL)
);
-- A person's shares: the list "shared by me" and the limit on live ones.
CREATE INDEX result_shares_sharer ON result_shares (org_id, workspace_id, sharer, created_at);
-- The sweep: copies that ran too long, shares past their end, files still to remove, rows past their 90 days.
CREATE INDEX result_shares_copying ON result_shares (created_at) WHERE state = 'copying';
CREATE INDEX result_shares_ending ON result_shares (ends_at) WHERE state = 'ready';
CREATE INDEX result_shares_files ON result_shares (ended_at) WHERE ended_at IS NOT NULL AND files_removed_at IS NULL;
CREATE INDEX result_shares_ended ON result_shares (ended_at) WHERE ended_at IS NOT NULL;
-- The sweep reads ids, states and times, never the title, the columns or whose share it is.
SELECT tenancy_apply('result_shares', 'workspace', 'org_id',
                     ARRAY['org_id', 'workspace_id', 'id', 'state', 'created_at', 'ends_at', 'ended_at',
                           'files_removed_at']);
GRANT UPDATE (state, end_reason, ended_at) ON result_shares TO krishiv_platform_xorg;

-- The people a share is for, besides its sharer. `principal` has no foreign key, as `sharer` above.
CREATE TABLE result_share_people (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    share_id uuid NOT NULL,
    principal uuid NOT NULL,
    added_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (org_id, workspace_id, share_id, principal),
    FOREIGN KEY (org_id, workspace_id, share_id)
        REFERENCES result_shares (org_id, workspace_id, id) ON DELETE CASCADE
);
-- "Shared with me", and the shares a person who leaves is taken off.
CREATE INDEX result_share_people_principal ON result_share_people (org_id, workspace_id, principal);
-- A row goes with its share; the cross-organization role reads only which share it is of.
SELECT tenancy_apply('result_share_people', 'workspace', 'org_id', ARRAY['org_id', 'workspace_id', 'share_id']);
