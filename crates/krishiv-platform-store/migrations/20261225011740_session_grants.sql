-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
-- The grants of the sessions open on a compute's member: one row a session, with who it is bound to.
SET lock_timeout = '5s';

-- `id_sha256`: only the hash of the grant's id is kept. `actor`, `delegated_by` and `acting_app` are as the member
-- sent them at the open. A row goes 24 hours after its last renewal (the store's housekeeping), or with its member.
-- `principal_id` has no foreign key: a deleted principal's session must still be answered as one that has ended.
CREATE TABLE session_grants (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    member_id uuid NOT NULL,
    -- The subject of the session's events and their `seq`: 1 at the open, one more at each close and reopening.
    id uuid NOT NULL DEFAULT gen_random_uuid(),
    version bigint NOT NULL DEFAULT 1,
    session_id text NOT NULL CHECK (length(session_id) BETWEEN 22 AND 64),
    id_sha256 bytea NOT NULL CHECK (octet_length(id_sha256) = 32),
    principal_id uuid NOT NULL,
    actor text CHECK (length(actor) BETWEEN 1 AND 2048),
    delegated_by text CHECK (length(delegated_by) BETWEEN 1 AND 2048),
    acting_app text CHECK (length(acting_app) BETWEEN 1 AND 2048),
    opened_at timestamptz NOT NULL DEFAULT now(),
    renewed_at timestamptz NOT NULL DEFAULT now(),
    closed_at timestamptz,
    PRIMARY KEY (org_id, workspace_id, member_id, session_id),
    FOREIGN KEY (org_id, workspace_id, member_id)
        REFERENCES compute_members (org_id, workspace_id, id) ON DELETE CASCADE
);
CREATE INDEX session_grants_renewed ON session_grants (renewed_at);
-- The cross-organization role ends the sessions of a member that is gone and of a grant that expired, and says so
-- (`session.changed`): it reads what that event names, never a hash or whom a session acts for.
SELECT tenancy_apply('session_grants', 'workspace',
                     xorg_select => ARRAY['org_id', 'workspace_id', 'member_id', 'id', 'version', 'session_id',
                                          'principal_id', 'renewed_at', 'closed_at']);
GRANT UPDATE (closed_at, version) ON session_grants TO krishiv_platform_xorg;
