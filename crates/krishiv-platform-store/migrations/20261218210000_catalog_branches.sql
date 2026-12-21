-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv authors
-- Zero-copy branches (platform 0.2 bundle C2, journeys J14 and J-DEV; krishiv-platform-catalog `branches`).
-- A branch is metadata only: its create writes one `branches` row and one `branch_tables` row per table in scope,
-- holding the table's metadata file at that moment (a consistent cut, no object-store call). The table's Iceberg ref
-- `krishiv-branch-<id>` is made by the branch's first write to it; whether it exists is read from the table's stored
-- metadata, so no column says it. Discard, asked or by `expires_at`, marks the row `discarding`; housekeeping removes
-- the refs, then the rows, the `branches` row last. Names follow tenancy section 3 rules 1 and 2, unique among live
-- branches.
SET lock_timeout = '5s';

CREATE TABLE branches (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    id uuid NOT NULL,
    name text NOT NULL CHECK (name ~ '^[A-Za-z][A-Za-z0-9_-]{0,62}$'),
    -- The name's ASCII lower case, made by the catalog (`BranchName::key`; never Postgres `lower()`).
    name_key text NOT NULL CHECK (name_key ~ '^[a-z][a-z0-9_-]{0,62}$' AND name_key <> 'main'),
    -- `workspace`: every managed Iceberg table live at the create; `table`: the one `table_id`.
    scope text NOT NULL CHECK (scope IN ('workspace', 'table')),
    table_id uuid,
    state text NOT NULL DEFAULT 'live' CHECK (state IN ('live', 'discarding')),
    created_by uuid NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    -- A branch pins snapshots, so each one ends: at most 90 days (`branches::MAX_LIFE_DAYS`).
    expires_at timestamptz NOT NULL,
    discarded_at timestamptz,
    PRIMARY KEY (org_id, workspace_id, id),
    FOREIGN KEY (org_id, workspace_id) REFERENCES workspaces (org_id, id),
    -- A purged table takes its own branch with it (its refs went with the table's metadata).
    FOREIGN KEY (org_id, workspace_id, table_id) REFERENCES tables (org_id, workspace_id, object_id)
        ON DELETE CASCADE,
    CHECK (expires_at > created_at AND expires_at <= created_at + interval '90 days'),
    CHECK ((scope = 'table') = (table_id IS NOT NULL)),
    CHECK ((state = 'discarding') = (discarded_at IS NOT NULL))
);
CREATE UNIQUE INDEX branches_live_name ON branches (org_id, workspace_id, name_key) WHERE state = 'live';
-- The foreign key's side of a table's purge.
CREATE INDEX branches_table ON branches (org_id, workspace_id, table_id) WHERE table_id IS NOT NULL;
-- The expiry sweep, over every workspace.
CREATE INDEX branches_expiry ON branches (expires_at) WHERE state = 'live';
SELECT tenancy_apply('branches', 'workspace');

CREATE TABLE branch_tables (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    branch_id uuid NOT NULL,
    table_id uuid NOT NULL,
    base_metadata_location text NOT NULL,
    -- `main`'s snapshot in the base file. The create copies it from the `commit_log` row of that same file and sets
    -- `base_resolved`; without such a row (the log is kept 400 days) it stays false until the file is read, and until
    -- then every snapshot of the table is pinned. Resolved and null: the table had no snapshot.
    base_snapshot_id bigint,
    base_resolved boolean NOT NULL DEFAULT false,
    CHECK (base_resolved OR base_snapshot_id IS NULL),
    PRIMARY KEY (org_id, workspace_id, branch_id, table_id),
    FOREIGN KEY (org_id, workspace_id, branch_id) REFERENCES branches (org_id, workspace_id, id) ON DELETE CASCADE,
    FOREIGN KEY (org_id, workspace_id, table_id) REFERENCES tables (org_id, workspace_id, object_id)
        ON DELETE CASCADE
);
-- The commit path's pin check and the metadata-file pass ask "which live branches pin this table".
CREATE INDEX branch_tables_table ON branch_tables (org_id, workspace_id, table_id);
-- The housekeeping that reads the bases the create did not know, over every workspace.
CREATE INDEX branch_tables_unread ON branch_tables (branch_id, table_id) WHERE NOT base_resolved;
SELECT tenancy_apply('branch_tables', 'workspace');

-- The branch a commit was made through; null for a commit on the table itself. No foreign key: the log outlives the
-- branch. Whoever starts work on a change of `main` skips the rows that have one.
ALTER TABLE commit_log ADD COLUMN branch_id uuid;
