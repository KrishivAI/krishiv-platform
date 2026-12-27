-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
-- `request_budgets` (PL3): the request points of a principal and of an organization, shared by every `platformd` of
-- the install.
SET lock_timeout = '5s';

-- Unlogged: a count lives for seconds, and a crash that empties the table only gives everyone a full budget.
-- Updated on every counted request, so a page keeps room for the new row beside the old one.
CREATE UNLOGGED TABLE request_budgets (
    org_id uuid NOT NULL REFERENCES organizations (id) ON DELETE CASCADE,
    -- A person or a service principal; the organization's own id for the organization's budget.
    holder_id uuid NOT NULL,
    -- When all the holder's points are back, by the database's clock; in the past: they are.
    full_at timestamptz NOT NULL,
    PRIMARY KEY (org_id, holder_id)
) WITH (fillfactor = 50);
SELECT tenancy_apply('request_budgets', 'organization');
