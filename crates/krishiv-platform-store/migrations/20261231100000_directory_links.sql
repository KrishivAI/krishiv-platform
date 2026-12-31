-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
-- Which people and teams a directory outside the platform manages, and what that directory calls them.
SET lock_timeout = '5s';

CREATE TABLE directory_links (
    org_id uuid NOT NULL,
    principal_id uuid NOT NULL,
    -- The principal's kind, so that a person and a team may have the same id in the directory.
    kind text NOT NULL CHECK (kind IN ('person', 'team')),
    -- The name of the extension that manages it. A link counts only while the running program has that extension.
    source text NOT NULL CHECK (source ~ '^[a-z][a-z0-9]{0,19}$'),
    external_id text NOT NULL CHECK (external_id <> '' AND octet_length(external_id) <= 1024),
    created_at timestamptz NOT NULL DEFAULT now(),
    -- One directory per principal: two would undo each other's changes.
    PRIMARY KEY (org_id, principal_id),
    CONSTRAINT directory_links_external_id UNIQUE (org_id, source, kind, external_id),
    CONSTRAINT directory_links_principal FOREIGN KEY (org_id, principal_id)
        REFERENCES principals (org_id, id) ON DELETE CASCADE
);
SELECT tenancy_apply('directory_links', 'organization', xorg_select => ARRAY['org_id', 'principal_id']);
