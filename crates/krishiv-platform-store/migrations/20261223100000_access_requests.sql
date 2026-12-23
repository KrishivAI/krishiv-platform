-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
-- Access requests (ACC-S, `design/platform-0.3-access-requests.md`): a person asks for verbs on an object they see
-- and may not use; whoever holds `MANAGE` on it approves or declines. A new table only.
SET lock_timeout = '5s';

-- A request. `object_type` and `object_id` name the object as `grants` does. `verbs` are the wire words asked for;
-- an approval replaces them with the verbs it granted. `version` rises with every change. `withdrawn` has no route
-- yet: the state is here so that adding one needs no migration.
CREATE TABLE access_requests (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    id uuid NOT NULL,
    requester_id uuid NOT NULL,
    object_type text NOT NULL CHECK (object_type <> ''),
    object_id text NOT NULL CHECK (octet_length(object_id) BETWEEN 1 AND 1100),
    verbs text[] NOT NULL CHECK (cardinality(verbs) BETWEEN 1 AND 8 AND array_position(verbs, NULL) IS NULL),
    message text NOT NULL DEFAULT '' CHECK (char_length(message) <= 500),
    state text NOT NULL DEFAULT 'open' CHECK (state IN ('open', 'approved', 'declined', 'withdrawn')),
    created_at timestamptz NOT NULL DEFAULT now(),
    decided_by uuid,
    decided_at timestamptz,
    version bigint NOT NULL DEFAULT 1,
    PRIMARY KEY (org_id, workspace_id, id),
    FOREIGN KEY (org_id, workspace_id) REFERENCES workspaces (org_id, id),
    CHECK ((state = 'open') = (decided_at IS NULL)),
    CHECK ((state IN ('approved', 'declined')) = (decided_by IS NOT NULL))
);
-- One open request per person and object: asking again updates it.
CREATE UNIQUE INDEX access_requests_open ON access_requests (org_id, workspace_id, requester_id, object_type, object_id)
    WHERE state = 'open';
-- The two halves of the list, newest first: the caller's own, and every open one.
CREATE INDEX access_requests_own ON access_requests (org_id, workspace_id, requester_id, created_at DESC, id DESC);
CREATE INDEX access_requests_waiting ON access_requests (org_id, workspace_id, created_at DESC, id DESC)
    WHERE state = 'open';
-- The purge of an object.
CREATE INDEX access_requests_object ON access_requests (org_id, workspace_id, object_id COLLATE "C");
SELECT tenancy_apply('access_requests', 'workspace');
