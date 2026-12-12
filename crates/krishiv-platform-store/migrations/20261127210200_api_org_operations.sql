-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv authors
-- `org_operations` (API0-2): an organization's long work (a workspace being created has its operation here),
-- served at `/api/v1/org/operations/{op}`. The columns of `operations` without `workspace_id`: a table is a
-- workspace table or an organization table and nothing between (`tenancy.md` section 4 rule 1).
SET lock_timeout = '5s';

CREATE TABLE org_operations (
    org_id uuid NOT NULL REFERENCES organizations (id),
    id uuid NOT NULL,
    kind text NOT NULL,
    state text NOT NULL DEFAULT 'pending'
        CHECK (state IN ('pending', 'running', 'succeeded', 'failed', 'cancelled')),
    target_type text NOT NULL,
    target_id uuid NOT NULL,
    progress jsonb,
    error jsonb,
    result_type text,
    result_id uuid,
    created_by uuid NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    finished_at timestamptz,
    version bigint NOT NULL DEFAULT 1,
    PRIMARY KEY (org_id, id),
    CHECK ((state IN ('succeeded', 'failed', 'cancelled')) = (finished_at IS NOT NULL)),
    CHECK ((state = 'failed') = (error IS NOT NULL)),
    CHECK ((result_type IS NULL) = (result_id IS NULL))
);
SELECT tenancy_apply('org_operations', 'organization');
