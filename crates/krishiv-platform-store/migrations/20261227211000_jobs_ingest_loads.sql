-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
--
-- The loads an ingest stream has issued: one row per load, written before the load starts. A stream is a target table
-- and a source (a connection and the name of the remote object). A number is held once per stream, so of two runs that
-- ask at once one is refused. A row outlives the stream's definition: there is no foreign key to the job or the run.

SET lock_timeout = '5s';

CREATE TABLE ingest_loads (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    table_id uuid NOT NULL,
    connection_id uuid NOT NULL,
    remote text NOT NULL,
    number bigint NOT NULL,
    mode text NOT NULL,
    cursor_column text,
    from_position text,
    to_position text,
    replaces boolean NOT NULL,
    run_id uuid NOT NULL,
    base_snapshot bigint,
    issued_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    PRIMARY KEY (org_id, workspace_id, table_id, connection_id, remote, number),
    FOREIGN KEY (org_id, workspace_id) REFERENCES workspaces (org_id, id)
);

SELECT tenancy_apply('ingest_loads', 'workspace');
