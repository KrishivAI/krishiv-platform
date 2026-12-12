-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv authors
-- The router's address table: `router_rows` is the table as it is, `router_changes` the changes in version order
-- that a connected router's stream reads.
--
-- Both are written in the transaction that changes what the router reads (the reconcile pass, `:start`, `:stop`),
-- one version a changed row, taken from `router_table_version` after the compute's claim row is locked; the
-- counter's row lock holds the next writer until this one commits, so versions commit in order with no gap.
--
-- Not the shared outbox (reading, section 4.2 says "a row in the outbox"): its rows are read by the tenants' own
-- event streams and webhooks, and these carry in-cell member addresses; the reconcile loop's role may not insert
-- into it; and its order is per organization, the table's is one for the install.
--
-- `name` is without the install's domain, which the reader adds: `<compute label>[-f].<workspace label>.<region>`.
-- `content` is the row as the stream sends it, without `name` and `version`.
SET lock_timeout = '5s';

CREATE TABLE router_rows (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    compute_id uuid NOT NULL,
    name text NOT NULL CHECK (name <> '' AND name = lower(name)),
    content jsonb NOT NULL CHECK (jsonb_typeof(content) = 'object'),
    version bigint NOT NULL CHECK (version > 0),
    PRIMARY KEY (org_id, workspace_id, name),
    FOREIGN KEY (org_id, workspace_id, compute_id) REFERENCES computes (org_id, workspace_id, id) ON DELETE CASCADE
);
CREATE INDEX router_rows_compute ON router_rows (org_id, workspace_id, compute_id);
SELECT tenancy_apply('router_rows', 'workspace');

-- `content` null: the name has no row any more. Kept an hour (the housekeeping loop removes older ones): a stream
-- that fell behind what is kept ends, and the router's next connection starts from a snapshot.
CREATE TABLE router_changes (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    version bigint NOT NULL CHECK (version > 0),
    name text NOT NULL CHECK (name <> '' AND name = lower(name)),
    content jsonb CHECK (jsonb_typeof(content) = 'object'),
    at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (org_id, workspace_id, version),
    FOREIGN KEY (org_id, workspace_id) REFERENCES workspaces (org_id, id)
);
CREATE INDEX router_changes_version ON router_changes (version);
CREATE INDEX router_changes_at ON router_changes (at);
SELECT tenancy_apply('router_changes', 'workspace');

-- The reconcile loop writes both under the compute's settings (section 4.2); its `DELETE` is the kind's default.
GRANT INSERT, UPDATE (content, version) ON router_rows TO krishiv_platform_xorg;
GRANT INSERT ON router_changes TO krishiv_platform_xorg;
