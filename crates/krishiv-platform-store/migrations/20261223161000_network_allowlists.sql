-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv authors
-- RT-T3 (`design/platform-specs/router.md` section 6.1): the workspace's network allowlist, one per workspace,
-- absent until an admin saves one (absent reads as mode `off`). The router gets it in every row of the workspace
-- (`router_rows`, `allowlist_ref`); the write rewrites those rows in its own transaction.
--
-- `cidr` is PostgreSQL's own type, which holds no bits right of the mask: the API stores the network, never a host
-- address with a short prefix. The limit of 200 entries is the API's.
SET lock_timeout = '5s';

CREATE TABLE network_allowlists (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    id uuid NOT NULL,
    version bigint NOT NULL DEFAULT 1 CHECK (version > 0),
    mode text NOT NULL CHECK (mode IN ('off', 'allowlist', 'private_link_only')),
    updated_by uuid NOT NULL,
    updated_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (org_id, workspace_id, id),
    UNIQUE (org_id, workspace_id),
    FOREIGN KEY (org_id, workspace_id) REFERENCES workspaces (org_id, id)
);
SELECT tenancy_apply('network_allowlists', 'workspace');

CREATE TABLE network_allowlist_entries (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    allowlist_id uuid NOT NULL,
    cidr cidr NOT NULL,
    label text NOT NULL DEFAULT '',
    created_by uuid NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (org_id, workspace_id, allowlist_id, cidr),
    FOREIGN KEY (org_id, workspace_id, allowlist_id) REFERENCES network_allowlists (org_id, workspace_id, id)
        ON DELETE CASCADE
);
SELECT tenancy_apply('network_allowlist_entries', 'workspace');
