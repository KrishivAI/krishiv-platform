-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
-- Webhooks (`api.md` section 8a): `webhook_endpoints`, one row per address a workspace gave, and
-- `webhook_deliveries`, one row per attempt to send an event to it (kept 7 days).
--
-- Both are workspace tables under forced row security (`tenancy_apply`). The signing secret is never stored here:
-- `secret_ref` and, during a rotation, `previous_secret_ref` name it in the secrets store. `position` is the last
-- outbox position sent or passed over; an `active` endpoint holds the outbox's later rows back from removal
-- (D 4 a). The sender's writes as the cross-organization role come with the sender, each a grant line.
SET lock_timeout = '5s';

CREATE TABLE webhook_endpoints (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    id uuid NOT NULL,
    name text NOT NULL CHECK (char_length(name) BETWEEN 1 AND 64),
    name_key text NOT NULL,
    -- No user or password in the address: a credential there would sit in backups and audit `changes`.
    url text NOT NULL CHECK (char_length(url) <= 2048 AND url ~ '^https?://[^/?#@]+([/?#]|$)'),
    event_types text[] NOT NULL CHECK (cardinality(event_types) BETWEEN 1 AND 100),
    secret_ref text NOT NULL,
    previous_secret_ref text,
    previous_secret_until timestamptz,
    state text NOT NULL DEFAULT 'active' CHECK (state IN ('active', 'paused', 'failing')),
    state_reason text CHECK (char_length(state_reason) <= 200),
    position bigint NOT NULL CHECK (position >= 0),
    owner_id uuid NOT NULL,
    version bigint NOT NULL DEFAULT 1 CHECK (version > 0),
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    CHECK ((previous_secret_ref IS NULL) = (previous_secret_until IS NULL)),
    PRIMARY KEY (org_id, workspace_id, id),
    UNIQUE (org_id, workspace_id, name_key),
    FOREIGN KEY (org_id, workspace_id) REFERENCES workspaces (org_id, id)
);
-- The outbox's removal asks for the oldest position an active endpoint still needs.
CREATE INDEX webhook_endpoints_active_position ON webhook_endpoints (position) WHERE state = 'active';
SELECT tenancy_apply('webhook_endpoints', 'workspace');

CREATE TABLE webhook_deliveries (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    endpoint_id uuid NOT NULL,
    event_id uuid NOT NULL,
    attempt integer NOT NULL CHECK (attempt > 0),
    -- The receiver's HTTP status; null when it gave none (refused address, connection or deadline).
    status integer CHECK (status BETWEEN 100 AND 599),
    duration_ms bigint NOT NULL CHECK (duration_ms >= 0),
    at timestamptz NOT NULL DEFAULT statement_timestamp(),
    PRIMARY KEY (org_id, workspace_id, endpoint_id, event_id, attempt),
    FOREIGN KEY (org_id, workspace_id, endpoint_id)
        REFERENCES webhook_endpoints (org_id, workspace_id, id) ON DELETE CASCADE
);
CREATE INDEX webhook_deliveries_at ON webhook_deliveries (org_id, workspace_id, endpoint_id, at);
SELECT tenancy_apply('webhook_deliveries', 'workspace');
