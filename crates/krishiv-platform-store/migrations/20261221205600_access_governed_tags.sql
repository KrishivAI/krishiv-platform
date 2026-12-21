-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
-- Governed tags (ID-2, `design/platform-id2-governed-tags.md`): a tag is a workspace object with an owner, a sibling
-- of catalogs; an assignment puts it, with one of its values, on a catalog object or a column of one; a grant on a tag
-- (`grants.object_type = 'tag'`) is a tag-based grant. New tables only: nothing existing is locked past the catalog
-- change.
SET lock_timeout = '5s';

-- A tag. `key` as written in NFC, `key_norm` the compare form (lower case), unique among the workspace's tags.
-- `allowed_values` empty: the tag has no value, and every assignment's `value` is ''. Otherwise every assignment
-- names one of them (the API checks it in the assignment's transaction, which locks the tag row).
CREATE TABLE tags (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    id uuid NOT NULL,
    key text NOT NULL CHECK (char_length(key) BETWEEN 1 AND 255),
    key_norm text NOT NULL CHECK (key_norm <> ''),
    allowed_values text[] NOT NULL DEFAULT '{}' CHECK (
        cardinality(allowed_values) <= 100 AND array_position(allowed_values, NULL) IS NULL
    ),
    description text CHECK (description IS NULL OR char_length(description) <= 2000),
    owner_id uuid NOT NULL,
    created_by uuid NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    version bigint NOT NULL DEFAULT 1,
    PRIMARY KEY (org_id, workspace_id, id),
    FOREIGN KEY (org_id, workspace_id) REFERENCES workspaces (org_id, id)
);
CREATE UNIQUE INDEX tags_key ON tags (org_id, workspace_id, key_norm);
SELECT tenancy_apply('tags', 'workspace');

-- A tag on an object (`object_type`, `object_id` as `grants` names them) or on one of its columns (`column_name`
-- the catalog's stored column name; '' for the object itself). One value per tag per object or column. A tag's
-- assignments go with it.
CREATE TABLE tag_assignments (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    id uuid NOT NULL,
    tag_id uuid NOT NULL,
    object_type text NOT NULL CHECK (object_type IN ('catalog', 'foreign_catalog', 'schema', 'table', 'view',
                                                     'materialized_view', 'streaming_table', 'volume')),
    object_id text NOT NULL CHECK (octet_length(object_id) <= 1100),
    column_name text NOT NULL DEFAULT '' CHECK (char_length(column_name) <= 255),
    value text NOT NULL DEFAULT '' CHECK (char_length(value) <= 255),
    assigned_by uuid NOT NULL,
    assigned_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (org_id, workspace_id, id),
    FOREIGN KEY (org_id, workspace_id, tag_id) REFERENCES tags (org_id, workspace_id, id) ON DELETE CASCADE,
    -- Only a table, a view or one of their kinds has columns.
    CHECK (column_name = '' OR object_type IN ('table', 'view', 'materialized_view', 'streaming_table'))
);
CREATE UNIQUE INDEX tag_assignments_one ON tag_assignments (org_id, workspace_id, tag_id, object_type, object_id,
                                                            column_name);
-- The checker's read: the tags on the nodes of one path.
CREATE INDEX tag_assignments_object ON tag_assignments (org_id, workspace_id, object_type, object_id);
SELECT tenancy_apply('tag_assignments', 'workspace');
