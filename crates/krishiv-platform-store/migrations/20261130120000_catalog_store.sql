-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv authors
-- CT-T1 (CAT-A): the catalog's own tables, the part every object's life needs: `catalogs`, `schemas`, `objects` and
-- the phase-1 kind tables `tables`, `views`, `functions`, with `workspace_old_names` for the renamed warehouse
-- (section 3.2). The rest of section 3.1 comes with the work items that write it: volumes and files with CT-T5,
-- secrets, connections, storage credentials and external locations with CT-T6s and CT-T6, the commit log, refused
-- commits, table writes, vended keys and the schema byte deltas with CT-T3 and CT-T4, the maintenance tables with
-- CT-T8. Grants are identity's tables (section 5.1a), not the catalog's.
--
-- Every row carries `org_id`, `workspace_id`, a key `(org_id, workspace_id, id)`, keys to its parent that include
-- the tenancy columns, `created_at`, `updated_at`, `created_by` and `version`. A name is stored as written in NFC
-- (`name`) with its key (`name_key` = nfc(fold(nfc(name))), computed in Rust by `krishiv_platform_catalog::names`,
-- never by `lower()`); uniqueness is on the key over live rows, so a dropped object's name is free at once (section
-- 10). `owner_id` and `created_by` are principal ids; their key to `principals` comes when identity's tables are on
-- main (SH1-1).
SET lock_timeout = '5s';

-- The fold version the keys of this database were made with (section 3.2): `platformd` will refuse to start when it
-- differs from `krishiv_platform_catalog::FOLD_VERSION` (the start check comes with CT-T3a); a new version comes only
-- with a migration that recomputes every `name_key`.
INSERT INTO install_settings (key, value, set_by) VALUES ('catalog.fold_version', '1', 'migration');

-- Catalogs (section 4). The four defaults carry `role`, one live catalog of each role per workspace; `system` is
-- the only `system` catalog and has no location. `location_id` names an external location (CT-T6) and
-- `connection_id` a connection (a foreign catalog, phase 2); their keys come with those tables.
CREATE TABLE catalogs (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    id uuid NOT NULL,
    name text NOT NULL,
    name_key text NOT NULL,
    kind text NOT NULL CHECK (kind IN ('managed', 'external', 'foreign', 'system', 'shared_in')),
    role text CHECK (role IN ('workspace', 'users', 'admin', 'system')),
    location_id uuid,
    connection_id uuid,
    options jsonb NOT NULL DEFAULT '{}' CHECK (jsonb_typeof(options) = 'object'),
    owner_id uuid NOT NULL,
    isolation text NOT NULL DEFAULT 'open' CHECK (isolation IN ('open', 'workspace')),
    comment text,
    deleted_at timestamptz,
    purge_after timestamptz,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    created_by uuid NOT NULL,
    version bigint NOT NULL DEFAULT 1,
    PRIMARY KEY (org_id, workspace_id, id),
    FOREIGN KEY (org_id, workspace_id) REFERENCES workspaces (org_id, id),
    -- Null-safe: a `system` catalog without a role would sit outside `catalogs_live_role`.
    CHECK ((role IS NOT DISTINCT FROM 'system') = (kind = 'system')),
    -- The three per-workspace defaults are managed (section 4.1).
    CHECK (role IS NULL OR role NOT IN ('workspace', 'users', 'admin') OR kind = 'managed'),
    CHECK (kind <> 'system' OR location_id IS NULL),
    CHECK ((kind = 'foreign') = (connection_id IS NOT NULL)),
    CHECK (kind <> 'external' OR location_id IS NOT NULL),
    CHECK (name <> '' AND name_key <> ''),
    -- A foreign catalog is deleted hard (section 10): never in the trash.
    CHECK (deleted_at IS NULL OR kind <> 'foreign'),
    -- A dropped catalog in the trash always has its purge time, fixed at the drop (section 10).
    CHECK ((deleted_at IS NULL) = (purge_after IS NULL))
);
CREATE UNIQUE INDEX catalogs_live_name ON catalogs (org_id, workspace_id, name_key) WHERE deleted_at IS NULL;
CREATE UNIQUE INDEX catalogs_live_role ON catalogs (org_id, workspace_id, role)
    WHERE role IS NOT NULL AND deleted_at IS NULL;
SELECT tenancy_apply('catalogs', 'workspace');

-- Schemas. `personal_of` marks `users.<name>`, one live personal schema per person in a catalog (section 4.2).
CREATE TABLE schemas (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    id uuid NOT NULL,
    catalog_id uuid NOT NULL,
    name text NOT NULL,
    name_key text NOT NULL,
    owner_id uuid NOT NULL,
    properties jsonb NOT NULL DEFAULT '{}' CHECK (jsonb_typeof(properties) = 'object'),
    personal_of uuid,
    comment text,
    deleted_at timestamptz,
    purge_after timestamptz,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    created_by uuid NOT NULL,
    version bigint NOT NULL DEFAULT 1,
    PRIMARY KEY (org_id, workspace_id, id),
    FOREIGN KEY (org_id, workspace_id, catalog_id) REFERENCES catalogs (org_id, workspace_id, id),
    CHECK (name <> '' AND name_key <> ''),
    CHECK ((deleted_at IS NULL) = (purge_after IS NULL))
);
CREATE UNIQUE INDEX schemas_live_name ON schemas (org_id, workspace_id, catalog_id, name_key)
    WHERE deleted_at IS NULL;
CREATE UNIQUE INDEX schemas_live_personal ON schemas (org_id, workspace_id, catalog_id, personal_of)
    WHERE personal_of IS NOT NULL AND deleted_at IS NULL;
-- The key a catalog's schemas are read by, live or in the trash (the key check of a catalog's delete, its listing).
CREATE INDEX schemas_catalog ON schemas (org_id, workspace_id, catalog_id);
SELECT tenancy_apply('schemas', 'workspace');

-- One row per object of every kind in a schema (section 3.1); kind-specific data in the tables below. `ns_class`
-- is the name space (section 3.2), fixed by the kind: a table and a view share one, a function has its own.
-- `state` `staged` is a create the commit path has not finished (section 6.4); it holds its name until it is
-- committed or `expires_at` passes.
CREATE TABLE objects (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    id uuid NOT NULL,
    schema_id uuid NOT NULL,
    kind text NOT NULL CHECK (kind IN ('table', 'view', 'metric_view', 'materialized_view', 'streaming_table',
                                       'volume', 'function', 'secret', 'index', 'model', 'mcp_service',
                                       'registered_model', 'space')),
    ns_class text NOT NULL,
    name text NOT NULL,
    name_key text NOT NULL,
    owner_id uuid NOT NULL,
    comment text,
    properties jsonb NOT NULL DEFAULT '{}' CHECK (jsonb_typeof(properties) = 'object'),
    state text NOT NULL DEFAULT 'live' CHECK (state IN ('live', 'staged')),
    expires_at timestamptz,
    deleted_at timestamptz,
    purge_after timestamptz,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    created_by uuid NOT NULL,
    version bigint NOT NULL DEFAULT 1,
    PRIMARY KEY (org_id, workspace_id, id),
    FOREIGN KEY (org_id, workspace_id, schema_id) REFERENCES schemas (org_id, workspace_id, id),
    CHECK (ns_class = CASE
        WHEN kind IN ('table', 'view', 'metric_view', 'materialized_view', 'streaming_table') THEN 'relation'
        WHEN kind IN ('model', 'registered_model') THEN 'model'
        WHEN kind = 'mcp_service' THEN 'service'
        ELSE kind END),
    CHECK ((state = 'staged') = (expires_at IS NOT NULL)),
    CHECK (name <> '' AND name_key <> ''),
    -- `MODEL`, `MCP SERVICE`, `SPACE` and secrets are deleted hard (section 10): never in the trash.
    CHECK (deleted_at IS NULL OR kind NOT IN ('model', 'mcp_service', 'space', 'secret')),
    CHECK ((deleted_at IS NULL) = (purge_after IS NULL))
);
CREATE UNIQUE INDEX objects_live_name ON objects (org_id, workspace_id, schema_id, ns_class, name_key)
    WHERE deleted_at IS NULL;
-- The kind tables' key names the kind too, so a `tables` row can only hang on an object of kind `table`.
CREATE UNIQUE INDEX objects_kind ON objects (org_id, workspace_id, id, kind);
-- The key a schema's objects are read by, live or in the trash (the key check of a schema's delete, its trash
-- listing): `objects_live_name` is partial and does not serve them.
CREATE INDEX objects_schema ON objects (org_id, workspace_id, schema_id);
-- The trash's purge reads the rows whose time has come.
CREATE INDEX objects_purge ON objects (purge_after) WHERE deleted_at IS NOT NULL;
SELECT tenancy_apply('objects', 'workspace');

-- Tables (section 5.2). `managed` tables are Iceberg (MS9). Iceberg's pointer swap updates `metadata_location`
-- guarded by the previous value (section 6.4). A kind table's row goes with its object (`ON DELETE CASCADE`): the
-- trash's purge deletes the object.
CREATE TABLE tables (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    object_id uuid NOT NULL,
    kind text NOT NULL DEFAULT 'table' CHECK (kind = 'table'),
    format text NOT NULL CHECK (format IN ('iceberg', 'delta', 'parquet', 'csv', 'json')),
    location text NOT NULL,
    metadata_location text,
    metadata_version bigint,
    table_uuid uuid,
    managed boolean NOT NULL,
    stored_bytes bigint NOT NULL DEFAULT 0 CHECK (stored_bytes >= 0),
    policy_version bigint NOT NULL DEFAULT 0,
    reconciling boolean NOT NULL DEFAULT false,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    created_by uuid NOT NULL,
    version bigint NOT NULL DEFAULT 1,
    PRIMARY KEY (org_id, workspace_id, object_id),
    FOREIGN KEY (org_id, workspace_id, object_id, kind) REFERENCES objects (org_id, workspace_id, id, kind)
        ON DELETE CASCADE,
    CHECK (NOT managed OR format = 'iceberg')
);
SELECT tenancy_apply('tables', 'workspace');

-- Views (section 5.3): the SQL per dialect (`spark` for ours), definer rights by default.
CREATE TABLE views (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    object_id uuid NOT NULL,
    kind text NOT NULL DEFAULT 'view' CHECK (kind = 'view'),
    security text NOT NULL DEFAULT 'definer' CHECK (security IN ('definer', 'invoker')),
    dialects jsonb NOT NULL CHECK (jsonb_typeof(dialects) = 'object'),
    schema_json jsonb,
    metadata_location text,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    created_by uuid NOT NULL,
    version bigint NOT NULL DEFAULT 1,
    PRIMARY KEY (org_id, workspace_id, object_id),
    FOREIGN KEY (org_id, workspace_id, object_id, kind) REFERENCES objects (org_id, workspace_id, id, kind)
        ON DELETE CASCADE
);
SELECT tenancy_apply('views', 'workspace');

-- Functions (section 5.3): SQL bodies in phase 1; a Python body (phase 2) is a reference to a file in a volume at
-- a version, or inline text.
CREATE TABLE functions (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    object_id uuid NOT NULL,
    kind text NOT NULL DEFAULT 'function' CHECK (kind = 'function'),
    language text NOT NULL CHECK (language IN ('sql', 'python')),
    signature jsonb NOT NULL,
    body text NOT NULL,
    security text NOT NULL DEFAULT 'definer' CHECK (security IN ('definer', 'invoker')),
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    created_by uuid NOT NULL,
    version bigint NOT NULL DEFAULT 1,
    PRIMARY KEY (org_id, workspace_id, object_id),
    FOREIGN KEY (org_id, workspace_id, object_id, kind) REFERENCES objects (org_id, workspace_id, id, kind)
        ON DELETE CASCADE
);
SELECT tenancy_apply('functions', 'workspace');

-- A renamed workspace's old name, held 90 days (section 3.2): `GET /v1/config` with the old `warehouse` string
-- answers `KRISHIV_WAREHOUSE_RENAMED`, and `reserved_catalog_name` refuses the name for every other workspace of
-- the organization. So it is an organization table: another workspace's create reads it. Written by the rename
-- hook (CT-T2); a row whose `until` has passed counts for nothing and is deleted by the next rename hook of the
-- organization, so no loop needs a write grant. The rows go with their workspace (`ON DELETE CASCADE`): the
-- workspace's purge deletes its `workspaces` row and may not delete from an organization table. The column is
-- `renamed_workspace_id`, not section 3.1's `workspace_id`: in an organization table a `NOT NULL workspace_id`
-- reads as a workspace table made by mistake (the catalog check), and this one is not a tenancy column.
CREATE TABLE workspace_old_names (
    org_id uuid NOT NULL,
    renamed_workspace_id uuid NOT NULL,
    name_key text NOT NULL,
    until timestamptz NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (org_id, renamed_workspace_id, name_key),
    FOREIGN KEY (org_id, renamed_workspace_id) REFERENCES workspaces (org_id, id) ON DELETE CASCADE
);
CREATE INDEX workspace_old_names_key ON workspace_old_names (org_id, name_key);
SELECT tenancy_apply('workspace_old_names', 'organization');
