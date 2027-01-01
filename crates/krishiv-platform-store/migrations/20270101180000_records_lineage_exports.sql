-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
--
-- LI-3a: where a workspace sends its lineage as OpenLineage events, and how far it got. One row per workspace that an
-- admin set up; no row is "off". The export is off until an admin switches it on.
--
-- `position` is the last `lineage_events.position` that was sent or passed over, so the events themselves are the
-- queue and need no second copy. `header_value` is sealed for the address and the header's name. `claim` is the turn
-- that sends now; any change of the settings takes it away, and that turn then stops.
SET lock_timeout = '5s';

CREATE TABLE lineage_exports (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    enabled boolean NOT NULL DEFAULT false,
    -- No user or password in the address: a credential there would sit in backups and audit `changes`.
    url text CHECK (char_length(url) <= 2048 AND url ~ '^https?://[^/?#@]+([/?#]|$)'),
    header_name text CHECK (char_length(header_name) BETWEEN 1 AND 100),
    header_value bytea,
    -- The namespace of the jobs in what is sent.
    namespace text NOT NULL CHECK (octet_length(namespace) BETWEEN 1 AND 256),
    include_sql boolean NOT NULL DEFAULT false,
    include_personal boolean NOT NULL DEFAULT false,
    version bigint NOT NULL DEFAULT 1 CHECK (version > 0),
    set_by uuid NOT NULL,
    set_at timestamptz NOT NULL DEFAULT now(),
    position bigint NOT NULL DEFAULT 0 CHECK (position >= 0),
    attempts integer NOT NULL DEFAULT 0 CHECK (attempts >= 0),
    failing_since timestamptz,
    next_try_at timestamptz,
    last_success_at timestamptz,
    -- A fixed word or `status_<code>`, never text of the receiver.
    last_error text CHECK (char_length(last_error) <= 64),
    last_error_at timestamptz,
    -- Runs that the receiver refused, and runs given up after a day without an answer.
    failed_runs bigint NOT NULL DEFAULT 0 CHECK (failed_runs >= 0),
    claim uuid,
    claimed_until timestamptz,
    PRIMARY KEY (org_id, workspace_id),
    FOREIGN KEY (org_id, workspace_id) REFERENCES workspaces (org_id, id),
    CHECK ((header_name IS NULL) = (header_value IS NULL)),
    CHECK (url IS NOT NULL OR (header_name IS NULL AND NOT enabled))
);
SELECT tenancy_apply('lineage_exports', 'workspace', 'org_id',
                     ARRAY['org_id', 'workspace_id', 'enabled', 'next_try_at', 'claimed_until', 'position']);

-- The sender asks for a workspace's events after a position.
CREATE INDEX lineage_events_cursor ON lineage_events (org_id, workspace_id, position) WHERE position IS NOT NULL;
