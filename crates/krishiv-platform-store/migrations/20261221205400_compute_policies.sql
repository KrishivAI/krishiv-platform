-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
-- Compute policies: what a team or a person may choose for a
-- compute of one workspace. One row per subject; a subject without a row is not restricted by it. A null column
-- restricts nothing.
SET lock_timeout = '5s';

CREATE TABLE compute_policies (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    id uuid NOT NULL,
    subject_id uuid NOT NULL,
    subject_kind text NOT NULL CHECK (subject_kind IN ('person', 'service', 'agent', 'team')),
    sizes_allowed text[] CHECK (cardinality(sizes_allowed) BETWEEN 1 AND 100),
    max_size text CHECK (max_size <> ''),
    idle_min integer CHECK (idle_min > 0),
    idle_max integer CHECK (idle_max > 0),
    never_allowed boolean NOT NULL DEFAULT false,
    max_computes integer CHECK (max_computes >= 0),
    profiles_allowed text[] CHECK (cardinality(profiles_allowed) BETWEEN 1 AND 10),
    version bigint NOT NULL DEFAULT 1 CHECK (version > 0),
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    CHECK (idle_min <= idle_max),
    PRIMARY KEY (org_id, workspace_id, id),
    UNIQUE (org_id, workspace_id, subject_id),
    FOREIGN KEY (org_id, workspace_id) REFERENCES workspaces (org_id, id),
    FOREIGN KEY (org_id, subject_id) REFERENCES principals (org_id, id)
);
SELECT tenancy_apply('compute_policies', 'workspace');
