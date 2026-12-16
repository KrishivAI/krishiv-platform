-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
-- The dashboards module's tables (`crates/krishiv-platform-dashboards/CLAUDE.md`, design 1 and 2):
-- `saved_queries` and `dashboards`, each row the current document and its version (the `ETag`), and
-- `object_versions`, one row per kept save. `alerts` and `alert_evaluations` come with piece 3.
--
-- Every table is a workspace table under forced row security (`tenancy_apply`). Names are `[a-z][a-z0-9_]*`, at
-- most 64 characters (the crate's name rule): `krishiv.yaml` and a panel's source name a saved query by it. Soft
-- delete: `deleted_at`; the name is free again at once (the live-row index). Version rows hold no foreign key to
-- the object: history outlives a delete, and a restore reads them.
SET lock_timeout = '5s';

CREATE TABLE saved_queries (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    id uuid NOT NULL,
    name text NOT NULL CHECK (name ~ '^[a-z][a-z0-9_]{0,63}$'),
    document jsonb NOT NULL CHECK (jsonb_typeof(document) = 'object'),
    version bigint NOT NULL DEFAULT 1 CHECK (version > 0),
    created_by uuid NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    deleted_at timestamptz,
    PRIMARY KEY (org_id, workspace_id, id),
    FOREIGN KEY (org_id, workspace_id) REFERENCES workspaces (org_id, id)
);
CREATE UNIQUE INDEX saved_queries_live_name ON saved_queries (org_id, workspace_id, name) WHERE deleted_at IS NULL;
SELECT tenancy_apply('saved_queries', 'workspace');

CREATE TABLE dashboards (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    id uuid NOT NULL,
    name text NOT NULL CHECK (name ~ '^[a-z][a-z0-9_]{0,63}$'),
    document jsonb NOT NULL CHECK (jsonb_typeof(document) = 'object'),
    version bigint NOT NULL DEFAULT 1 CHECK (version > 0),
    created_by uuid NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    deleted_at timestamptz,
    PRIMARY KEY (org_id, workspace_id, id),
    FOREIGN KEY (org_id, workspace_id) REFERENCES workspaces (org_id, id)
);
CREATE UNIQUE INDEX dashboards_live_name ON dashboards (org_id, workspace_id, name) WHERE deleted_at IS NULL;
SELECT tenancy_apply('dashboards', 'workspace');

-- One row per kept save (design 2). `n` counts from 1 per object; a save by the same author within a minute of
-- when their last kept row was first written (`started_at`, which a replace never moves) replaces that row's
-- document in place, so `n` has no gaps. Times are `statement_timestamp()`: a save that waited on the object's row
-- lock is stamped after the save it waited for, so `at` never goes backwards in `n` order. `tenancy_apply` grants
-- the app role UPDATE (needed for the replace) and DELETE on this table: "history only grows" is kept by the
-- dashboards store's code, which never deletes a row and replaces only the newest.
CREATE TABLE object_versions (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    kind text NOT NULL CHECK (kind IN ('saved_query', 'dashboard', 'alert')),
    object_id uuid NOT NULL,
    n bigint NOT NULL CHECK (n > 0),
    document jsonb NOT NULL CHECK (jsonb_typeof(document) = 'object'),
    author uuid NOT NULL,
    started_at timestamptz NOT NULL DEFAULT statement_timestamp(),
    at timestamptz NOT NULL DEFAULT statement_timestamp(),
    note text CHECK (char_length(note) <= 500),
    PRIMARY KEY (org_id, workspace_id, object_id, n),
    FOREIGN KEY (org_id, workspace_id) REFERENCES workspaces (org_id, id)
);
SELECT tenancy_apply('object_versions', 'workspace');
