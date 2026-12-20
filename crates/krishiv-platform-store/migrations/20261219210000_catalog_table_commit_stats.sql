-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv authors
-- OP2-2: the numbers of a table's snapshot summaries, for freshness and volume without a scan.
SET lock_timeout = '5s';

-- One row per commit that moves the head of `main`, written in the commit's own transaction; `seq` is the table's
-- `metadata_version` after the swap. `moved` is null for a new snapshot, and says how a ref move went otherwise. Each
-- number is what the writer's summary said, null when it said nothing readable. History, as `commit_log`: no key to
-- the table. Never billing or quota input.
CREATE TABLE table_commit_stats (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    table_id uuid NOT NULL,
    seq bigint NOT NULL CHECK (seq > 0),
    at timestamptz NOT NULL DEFAULT now(),
    snapshot_id bigint NOT NULL,
    moved text CHECK (moved IN ('forward', 'rollback')),
    format_version bigint NOT NULL,
    operation text,
    total_records bigint,
    added_records bigint,
    deleted_records bigint,
    total_position_deletes bigint,
    total_equality_deletes bigint,
    total_bytes bigint,
    inconsistent boolean NOT NULL DEFAULT false,
    PRIMARY KEY (org_id, workspace_id, table_id, seq),
    FOREIGN KEY (org_id, workspace_id) REFERENCES workspaces (org_id, id)
);
SELECT tenancy_apply('table_commit_stats', 'workspace');
