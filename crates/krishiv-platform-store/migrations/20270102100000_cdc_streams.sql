-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
--
-- Streams of changes, and the life of the replication slots that the platform
-- makes for them.
--
-- `ingest_streams` mirrors what the engine reports about each source table of
-- a pipeline. The record in the target's own commit decides a position; this
-- row only shows it. `ingest_events` is the history of a stream, and
-- `resync_requests` holds what a person asked for, saw and confirmed.
--
-- States and the other words are open text without a CHECK, as in `cdc_slots`:
-- a rolling upgrade writes a word the older program does not know.

SET lock_timeout = '5s';

-- What the objects on the source must match before the platform drops them, and
-- how far a drop has come. `drop_task_id` is the lock of a drop: whoever holds
-- its value may report the end, nobody else.
ALTER TABLE cdc_slots
    ADD COLUMN system_identifier text,
    ADD COLUMN database_name text,
    ADD COLUMN tables jsonb,
    ADD COLUMN wal_limit_bytes bigint,
    -- An update had the permission to make the objects and did not report, and another one got it since. What has the
    -- name may then be ours although a later creation was refused.
    ADD COLUMN creation_unsure boolean NOT NULL DEFAULT false,
    ADD COLUMN drop_task_id uuid,
    -- When it was asked, and then when a worker took it.
    ADD COLUMN drop_started_at timestamptz,
    ADD COLUMN drop_handed_out boolean NOT NULL DEFAULT false,
    ADD COLUMN next_drop_at timestamptz,
    ADD COLUMN drop_attempts integer NOT NULL DEFAULT 0,
    ADD COLUMN orphaned_at timestamptz,
    ADD COLUMN orphan_cause text,
    ADD COLUMN orphan_field text,
    -- When somebody was last told of the orphan.
    ADD COLUMN orphan_told_at timestamptz,
    -- Since when a reader should be connected (`active`), or need not be (`idle`).
    ADD COLUMN state_since timestamptz,
    -- When the monitor last asked for a reading, answered or not.
    ADD COLUMN check_asked_at timestamptz;

CREATE INDEX cdc_slots_drop ON cdc_slots (next_drop_at, drop_started_at)
    WHERE origin = 'managed' AND state IN ('dropping', 'orphaned');

CREATE TABLE ingest_streams (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    id uuid NOT NULL,
    -- `pipeline`. Other owners come later.
    owner_kind text NOT NULL,
    owner_id uuid NOT NULL,
    -- No foreign key: the history of a stream outlives its connection.
    connection_id uuid NOT NULL,
    source_object text NOT NULL,
    target_table text NOT NULL,
    target_table_id uuid,
    mode text NOT NULL,
    state text NOT NULL,
    position_display text,
    position_commit timestamptz,
    lag_seconds bigint,
    lag_bytes bigint,
    rows_copied bigint NOT NULL DEFAULT 0,
    rows_total bigint,
    -- Of the source's error only its class, SQLSTATE, constraint and table: its
    -- message can quote a row.
    last_error_class text,
    last_error_sqlstate text,
    last_error_constraint text,
    last_error_table text,
    last_seq bigint NOT NULL DEFAULT 0,
    -- Both are set before the record of a removed stream is finished.
    detached_at timestamptz,
    unpublished_at timestamptz,
    -- A person detached it while the deployed files still name the table, so a
    -- deploy of the same files does not add it back.
    excluded boolean NOT NULL DEFAULT false,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    version bigint NOT NULL DEFAULT 1 CHECK (version > 0),
    PRIMARY KEY (org_id, workspace_id, id),
    FOREIGN KEY (org_id, workspace_id) REFERENCES workspaces (org_id, id)
);

-- A removed stream is never revived: a table that is added back is a new row.
CREATE UNIQUE INDEX ingest_streams_live
    ON ingest_streams (org_id, workspace_id, owner_id, connection_id, source_object, target_table)
    WHERE state <> 'removed';

CREATE INDEX ingest_streams_owner
    ON ingest_streams (org_id, workspace_id, owner_id, source_object, id);

SELECT tenancy_apply('ingest_streams', 'workspace');

CREATE TABLE ingest_events (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    stream_id uuid NOT NULL,
    seq bigint NOT NULL,
    at timestamptz NOT NULL DEFAULT now(),
    kind text NOT NULL,
    before text,
    after text,
    -- Null when the platform or the engine did it.
    actor uuid,
    update_id uuid,
    PRIMARY KEY (org_id, workspace_id, stream_id, seq),
    FOREIGN KEY (org_id, workspace_id, stream_id)
        REFERENCES ingest_streams (org_id, workspace_id, id) ON DELETE CASCADE
);

-- What is older than 30 days is removed.
CREATE INDEX ingest_events_at ON ingest_events (at);

SELECT tenancy_apply('ingest_events', 'workspace');

CREATE TABLE resync_requests (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    id uuid NOT NULL,
    stream_id uuid NOT NULL,
    state text NOT NULL,
    reason text NOT NULL,
    estimate jsonb NOT NULL,
    -- What the sync does with the slot on the source, as the person was told.
    slots jsonb NOT NULL,
    tag_name text,
    requested_by uuid NOT NULL,
    confirmed_by uuid,
    confirmed_at timestamptz,
    update_id uuid,
    last_error_class text,
    created_at timestamptz NOT NULL DEFAULT now(),
    expires_at timestamptz NOT NULL,
    updated_at timestamptz NOT NULL DEFAULT now(),
    version bigint NOT NULL DEFAULT 1 CHECK (version > 0),
    PRIMARY KEY (org_id, workspace_id, id),
    FOREIGN KEY (org_id, workspace_id, stream_id)
        REFERENCES ingest_streams (org_id, workspace_id, id) ON DELETE CASCADE
);

-- One sync again at a time for a stream.
CREATE UNIQUE INDEX resync_requests_confirmed
    ON resync_requests (org_id, workspace_id, stream_id)
    WHERE state IN ('confirmed', 'running');

SELECT tenancy_apply('resync_requests', 'workspace');
