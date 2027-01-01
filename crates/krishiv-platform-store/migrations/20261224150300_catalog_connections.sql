-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
-- CR1-6: connections to external systems (the catalog design, section 2.3; the external databases design, sections 3
-- and 4). A connection belongs to a workspace, beside its catalogs, and holds no value of a secret: `secret_refs`
-- names the secrets by their ids, and the user name is an option. A foreign catalog names its connection in
-- `catalogs.connection_id`; the key from there comes with the foreign catalogs themselves.
SET lock_timeout = '5s';

CREATE TABLE connections (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    id uuid NOT NULL,
    name text NOT NULL,
    name_key text NOT NULL,
    -- Open text with no CHECK: a new kind is a manifest in the platform, not a migration.
    kind text NOT NULL CHECK (kind <> ''),
    options jsonb NOT NULL DEFAULT '{}' CHECK (jsonb_typeof(options) = 'object'),
    -- The kind's secret slots, each with the id of the secret that fills it. No key can point from here to `objects`:
    -- a secret that is gone leaves its id, and the connection then answers that it has none.
    secret_refs jsonb NOT NULL DEFAULT '{}' CHECK (jsonb_typeof(secret_refs) = 'object'),
    owner_id uuid NOT NULL,
    -- Which database it is, so that two connections to one database are seen as such: its address until a test of the
    -- connection reads what the database says of itself.
    database_identity text NOT NULL CHECK (database_identity <> ''),
    read_default boolean NOT NULL DEFAULT false,
    created_by uuid NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    version bigint NOT NULL DEFAULT 1 CHECK (version > 0),
    PRIMARY KEY (org_id, workspace_id, id),
    UNIQUE (org_id, workspace_id, name_key),
    FOREIGN KEY (org_id, workspace_id) REFERENCES workspaces (org_id, id),
    FOREIGN KEY (org_id, owner_id) REFERENCES principals (org_id, id),
    CHECK (name <> '' AND name_key <> '')
);
-- One connection of a workspace reads a database by default.
CREATE UNIQUE INDEX connections_read_default
    ON connections (org_id, workspace_id, database_identity) WHERE read_default;
SELECT tenancy_apply('connections', 'workspace');
