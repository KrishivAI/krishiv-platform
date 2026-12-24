-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv authors
-- RT-T3: what the router reports to `platformd` (`design/platform-specs/router.md` sections 6.2 and 7, readings RO15
-- and RO16). The router has no path into PostgreSQL; it sends again whatever it got no answer for, so both tables
-- make a repeated send count once.
SET lock_timeout = '5s';

-- One row per refusal count already added to `audit_denial_counts`: the router copy, its start (`incarnation`), the
-- minute as the copy sent it, and the counter's key. A copy keeps an undelivered count for 15 minutes, so the
-- housekeeping work `computes.router_receipts` removes rows past the hour.
CREATE TABLE router_count_receipts (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    router_id text NOT NULL,
    incarnation bigint NOT NULL,
    minute timestamptz NOT NULL,
    key_hash bytea NOT NULL CHECK (length(key_hash) = 32),
    received_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (org_id, workspace_id, router_id, incarnation, minute, key_hash),
    FOREIGN KEY (org_id, workspace_id) REFERENCES workspaces (org_id, id)
);
-- The housekeeping work's search over all organizations.
CREATE INDEX router_count_receipts_received ON router_count_receipts (received_at);
SELECT tenancy_apply('router_count_receipts', 'workspace');

-- The bytes one router copy passed for one compute and path in one hour. `id` is the router's hash of the copy, its
-- start, the hour and the key: a repeated send has the same id, and a copy restarted inside the hour another one.
-- No foreign key to `computes`: the record outlives the compute, as billing needs it to.
CREATE TABLE router_bytes (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    id text NOT NULL CHECK (id ~ '^[0-9a-f]{32}$'),
    period_start timestamptz NOT NULL CHECK (extract(epoch FROM period_start)::bigint % 3600 = 0),
    copy_id text NOT NULL,
    incarnation bigint NOT NULL,
    compute_id uuid NOT NULL,
    path text NOT NULL CHECK (path IN ('public', 'private_link')),
    bytes_in bigint NOT NULL CHECK (bytes_in >= 0),
    bytes_out bigint NOT NULL CHECK (bytes_out >= 0),
    connections bigint NOT NULL CHECK (connections >= 0),
    received_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (org_id, workspace_id, id),
    FOREIGN KEY (org_id, workspace_id) REFERENCES workspaces (org_id, id)
);
CREATE INDEX router_bytes_compute ON router_bytes (org_id, workspace_id, compute_id, period_start);
SELECT tenancy_apply('router_bytes', 'workspace');
