-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
-- Feature flags (FA-1): `flags`, what an organization changed about a flag the code declares, and `flag_rules`,
-- the value one workspace, or the whole organization, is given. A flag nobody changed has no row.
--
-- Both are organization tables under forced row security (`tenancy_apply`): a workspace's evaluation reads the
-- organization's rule too.
SET lock_timeout = '5s';

CREATE TABLE flags (
    org_id uuid NOT NULL REFERENCES organizations (id),
    key text NOT NULL CHECK (key ~ '^[a-z0-9_.]{3,64}$'),
    description text CHECK (char_length(description) <= 500),
    kind text NOT NULL CHECK (kind IN ('bool', 'variant')),
    default_value jsonb CHECK (jsonb_typeof(default_value) IN ('boolean', 'string')),
    state text NOT NULL DEFAULT 'active' CHECK (state IN ('active', 'archived')),
    owner_id uuid NOT NULL,
    version bigint NOT NULL DEFAULT 1 CHECK (version > 0),
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (org_id, key)
);
SELECT tenancy_apply('flags', 'organization');

CREATE TABLE flag_rules (
    org_id uuid NOT NULL,
    id uuid NOT NULL DEFAULT gen_random_uuid(),
    flag_key text NOT NULL,
    -- Null: the organization's rule.
    workspace_id uuid,
    value jsonb NOT NULL CHECK (jsonb_typeof(value) IN ('boolean', 'string')),
    expires_at timestamptz,
    version bigint NOT NULL DEFAULT 1 CHECK (version > 0),
    PRIMARY KEY (org_id, id),
    UNIQUE NULLS NOT DISTINCT (org_id, flag_key, workspace_id),
    FOREIGN KEY (org_id, flag_key) REFERENCES flags (org_id, key) ON DELETE CASCADE,
    FOREIGN KEY (org_id, workspace_id) REFERENCES workspaces (org_id, id) ON DELETE CASCADE
);
SELECT tenancy_apply('flag_rules', 'organization');
