-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv authors
-- CT-T4 part 2: what a commit's steps 7 and 8 write (6.4, 6.5): `commit_log`, `refused_commits`, the cached byte
-- total of a schema and its signed deltas. `table_writes` and `vended_keys` come with the key cutter.
SET lock_timeout = '5s';

-- One row per accepted commit, written in the commit's own transaction; `seq` is the table's `metadata_version`
-- after the swap, so the rows of a table are in commit order. History: no key to the table, which may be purged
-- before its rows are. Never an input to what is deleted (`storage.md` section 6.4 step 2).
CREATE TABLE commit_log (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    table_id uuid NOT NULL,
    seq bigint NOT NULL CHECK (seq > 0),
    write_id uuid,
    final boolean NOT NULL DEFAULT false,
    metadata_location text NOT NULL,
    snapshot_id bigint,
    committed_by uuid NOT NULL,
    compute_member text,
    support_id text,
    at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (org_id, workspace_id, table_id, seq),
    FOREIGN KEY (org_id, workspace_id) REFERENCES workspaces (org_id, id),
    -- A write's last commit (EN-S8) names its write.
    CHECK (NOT final OR write_id IS NOT NULL)
);
SELECT tenancy_apply('commit_log', 'workspace');

-- One row per metadata file step 6a wrote and step 7 refused, written in a transaction of its own after the refusal
-- (section 6.4), or dismissed by the on-call. Kept until the pass that removes the file deletes it. `reason` is the
-- error class, or `dismissed`.
CREATE TABLE refused_commits (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    table_id uuid NOT NULL,
    metadata_location text NOT NULL,
    reason text NOT NULL CHECK (reason <> ''),
    at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (org_id, workspace_id, table_id, metadata_location),
    FOREIGN KEY (org_id, workspace_id) REFERENCES workspaces (org_id, id)
);
SELECT tenancy_apply('refused_commits', 'workspace');

-- The cached total quotas are checked against (section 6.5). No CHECK on its sign: a measurement's write-back is
-- the measured sum plus later deltas, and a commit must not fail on the cache.
ALTER TABLE schemas ADD COLUMN schema_bytes bigint NOT NULL DEFAULT 0;

-- Each change to `schemas.schema_bytes`, in the same transaction; `at` is that transaction's time. The write-back
-- trims them to the rows after the measurement. A deleted schema's deltas say nothing more.
CREATE TABLE schema_byte_deltas (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    id uuid NOT NULL,
    schema_id uuid NOT NULL,
    at timestamptz NOT NULL DEFAULT now(),
    bytes bigint NOT NULL,
    source text NOT NULL CHECK (source IN ('commit', 'upload', 'expiry', 'delete', 'purge')),
    PRIMARY KEY (org_id, workspace_id, id),
    FOREIGN KEY (org_id, workspace_id, schema_id) REFERENCES schemas (org_id, workspace_id, id) ON DELETE CASCADE
);
CREATE INDEX schema_byte_deltas_schema ON schema_byte_deltas (org_id, workspace_id, schema_id, at);
SELECT tenancy_apply('schema_byte_deltas', 'workspace');
