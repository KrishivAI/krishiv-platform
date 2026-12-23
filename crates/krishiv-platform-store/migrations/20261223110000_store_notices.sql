-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
-- Notices (`api.md` section 3; `identity-access.md` section 6): what a person is told of a change that concerns
-- them. A module writes one in the transaction of the change it reports. A new table only.
SET lock_timeout = '5s';

-- A notice to one person. An organization's table: `workspace_id` is an ordinary column (null for a notice about
-- the person's own account), not a tenancy column, and the person reads theirs from every workspace at once. Every
-- read adds `principal_id` = the caller. The kinds are a closed list in code (`notices::Kind`), so a new one needs
-- no migration. A purged workspace takes its notices with it (they name nothing a reader can still open).
CREATE TABLE notices (
    org_id uuid NOT NULL,
    id uuid NOT NULL,
    principal_id uuid NOT NULL,
    workspace_id uuid,
    kind text NOT NULL CHECK (kind ~ '^[a-z][a-z0-9_]*(\.[a-z][a-z0-9_]*)*$' AND length(kind) <= 63),
    subject_kind text NOT NULL CHECK (subject_kind <> ''),
    subject_id text NOT NULL CHECK (octet_length(subject_id) BETWEEN 1 AND 1100),
    created_at timestamptz NOT NULL DEFAULT now(),
    dismissed_at timestamptz,
    PRIMARY KEY (org_id, id),
    FOREIGN KEY (org_id, principal_id) REFERENCES principals (org_id, id) ON DELETE CASCADE,
    FOREIGN KEY (org_id, workspace_id) REFERENCES workspaces (org_id, id) ON DELETE CASCADE
);
-- The person's list, newest first; it also serves the principal's cascade.
CREATE INDEX notices_own ON notices (org_id, principal_id, created_at DESC, id DESC);
-- The workspace's cascade.
CREATE INDEX notices_workspace ON notices (org_id, workspace_id) WHERE workspace_id IS NOT NULL;
-- Housekeeping's hourly reads by age, across every organization.
CREATE INDEX notices_created_at ON notices (created_at) WHERE dismissed_at IS NULL;
CREATE INDEX notices_dismissed_at ON notices (dismissed_at) WHERE dismissed_at IS NOT NULL;
SELECT tenancy_apply('notices', 'organization');

-- Housekeeping's `api.aged_rows` removes one organization's old notices at a time, under that organization's
-- settings (an entry of the testkit's `XORG_GRANTS`).
GRANT DELETE ON notices TO krishiv_platform_xorg;
