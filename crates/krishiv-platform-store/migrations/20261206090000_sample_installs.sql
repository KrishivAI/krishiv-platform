-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv authors
-- sample_installs (AO1-5): the workspace's install of the bundled sample `samples.tpch`. One row a workspace, so
-- a second `samples:install` answers the first one's operation and never makes a second copy; no row is the
-- page's `sample.state` `absent`.
--
-- The row names what the install made (the catalog, the schema and each table, as they were made), so a removal
-- drops only those ids and never an object a person made later under the same names. `operation_id` is the
-- workspace operation that runs the install; not a foreign key, since finished operations are removed after
-- 7 days and the row stays.
SET lock_timeout = '5s';

CREATE TABLE sample_installs (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    state text NOT NULL CHECK (state IN ('installing', 'installed', 'failed')),
    operation_id uuid NOT NULL,
    -- The person whose click installed it.
    created_by uuid NOT NULL,
    catalog_id uuid,
    schema_id uuid,
    table_ids uuid[] NOT NULL DEFAULT '{}' CHECK (cardinality(table_ids) <= 64),
    -- A failed install's class (`KRISHIV_SAMPLE_INSTALL_FAILED`, `KRISHIV_SAMPLE_CATALOG_TAKEN` when another
    -- catalog holds the name `samples`, or `KRISHIV_SAMPLE_NAME_TAKEN` when a person's schema or table holds a
    -- name of the sample's inside it); never a message.
    error_class text CHECK (error_class <> '' AND length(error_class) <= 255),
    created_at timestamptz NOT NULL DEFAULT now(),
    finished_at timestamptz,
    updated_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (org_id, workspace_id),
    FOREIGN KEY (org_id, workspace_id) REFERENCES workspaces (org_id, id),
    CHECK ((state = 'failed') = (error_class IS NOT NULL)),
    CHECK ((state = 'installing') = (finished_at IS NULL)),
    CHECK (state <> 'installed' OR (catalog_id IS NOT NULL AND schema_id IS NOT NULL)),
    CHECK (schema_id IS NULL OR catalog_id IS NOT NULL)
);
SELECT tenancy_apply('sample_installs', 'workspace');
