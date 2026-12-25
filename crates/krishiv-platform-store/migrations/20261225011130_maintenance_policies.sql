-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
--
-- Table maintenance settings: what Krishiv cleans in a table, and how long it keeps old data. A row without an
-- object holds the workspace's settings; a row with one holds that table's. A table's key wins over the
-- workspace's, key by key; a null key is inherited.

SET lock_timeout = '5s';

CREATE TABLE maintenance_policies (
    org_id                 uuid        NOT NULL,
    workspace_id           uuid        NOT NULL,
    id                     uuid        NOT NULL,
    object_id              uuid,
    object_kind            text        CHECK (object_kind = 'table'),
    expiry_enabled         boolean,
    expiry_keep_days       integer     CHECK (expiry_keep_days BETWEEN 1 AND 3650),
    expiry_keep_last       integer     CHECK (expiry_keep_last BETWEEN 1 AND 10000),
    orphans_enabled        boolean,
    orphans_older_than_days integer    CHECK (orphans_older_than_days BETWEEN 7 AND 3650),
    version                bigint      NOT NULL DEFAULT 1 CHECK (version > 0),
    created_at             timestamptz NOT NULL DEFAULT now(),
    updated_at             timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (org_id, workspace_id, id),
    CHECK ((object_id IS NULL) = (object_kind IS NULL)),
    UNIQUE NULLS NOT DISTINCT (org_id, workspace_id, object_id),
    FOREIGN KEY (org_id, workspace_id) REFERENCES workspaces (org_id, id),
    FOREIGN KEY (org_id, workspace_id, object_id, object_kind)
        REFERENCES objects (org_id, workspace_id, id, kind) ON DELETE CASCADE
);
SELECT tenancy_apply('maintenance_policies', 'workspace');
