-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
SET lock_timeout = '5s';

-- A workspace's quotas of people and service principals. The row with no holder is the workspace's default;
-- a null limit is no limit. Organization quotas are `org_quotas`.
CREATE TABLE quotas (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    id uuid NOT NULL,
    quota text NOT NULL CHECK (quota <> ''),
    holder_kind text CHECK (holder_kind IN ('person', 'service', 'agent', 'compute', 'workspace')),
    holder_id uuid,
    limit_value bigint CHECK (limit_value >= 0),
    unit text NOT NULL CHECK (unit <> ''),
    version bigint NOT NULL DEFAULT 1 CHECK (version > 0),
    CHECK ((holder_kind IS NULL) = (holder_id IS NULL)),
    PRIMARY KEY (org_id, workspace_id, id),
    UNIQUE NULLS NOT DISTINCT (org_id, workspace_id, quota, holder_id),
    FOREIGN KEY (org_id, workspace_id) REFERENCES workspaces (org_id, id)
);
SELECT tenancy_apply('quotas', 'workspace');

-- What a holder used of a quota at its last change. A holder under the default limit has no row in `quotas`,
-- so a row here is keyed by the quota's name and the holder.
CREATE TABLE quota_usage (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    quota text NOT NULL CHECK (quota <> ''),
    holder_id uuid NOT NULL,
    in_use bigint NOT NULL,
    state text NOT NULL CHECK (state IN ('ok', 'warned', 'exceeded')),
    measured_at timestamptz NOT NULL DEFAULT now(),
    reconciled_at timestamptz,
    PRIMARY KEY (org_id, workspace_id, quota, holder_id),
    FOREIGN KEY (org_id, workspace_id) REFERENCES workspaces (org_id, id)
);
SELECT tenancy_apply('quota_usage', 'workspace');
