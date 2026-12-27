-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
--
-- Replication slots the platform keeps an eye on. A slot is `managed` when a
-- pipeline made it and `watched` when a person who manages the connection
-- named one that something else made. The platform never drops a watched slot.
--
-- One row holds the latest reading. The monitor writes numbers and a state,
-- never a value of the connection.
--
-- States, origins and the other words are open text without a CHECK: a rolling
-- upgrade writes a word the older program does not know, and the older program
-- must still read the row.

SET lock_timeout = '5s';

CREATE TABLE cdc_slots (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    id uuid NOT NULL,
    connection_id uuid NOT NULL,
    slot_name text NOT NULL,
    origin text NOT NULL,
    publication text,
    publication_mode text,
    -- No foreign key: an orphaned slot outlives its pipeline.
    pipeline_id uuid,
    state text NOT NULL,
    on_wal_limit text NOT NULL DEFAULT 'alert',
    active boolean,
    retained_wal_bytes bigint,
    safe_wal_size bigint,
    wal_bound bigint,
    wal_rate bigint,
    confirmed_lsn text,
    wal_status text,
    failover boolean,
    server_version text,
    service text,
    -- The last samples, oldest first, that the alert rules read.
    samples jsonb NOT NULL DEFAULT '[]'::jsonb,
    checked_at timestamptz,
    last_check_error text,
    creation_started_at timestamptz,
    create_refused_at timestamptz,
    drop_confirmed_by uuid,
    created_by uuid NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    version bigint NOT NULL DEFAULT 1 CHECK (version > 0),
    PRIMARY KEY (org_id, workspace_id, id),
    UNIQUE (org_id, workspace_id, connection_id, slot_name),
    FOREIGN KEY (org_id, workspace_id) REFERENCES workspaces (org_id, id),
    FOREIGN KEY (org_id, workspace_id, connection_id)
        REFERENCES connections (org_id, workspace_id, id)
);

SELECT tenancy_apply('cdc_slots', 'workspace');
