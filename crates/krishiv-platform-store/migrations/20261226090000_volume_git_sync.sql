-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
-- Git volumes: the sync state of a volume of kind `git` (one row per volume) and, per file a sync wrote, the git
-- blob id it came from, so that a sync leaves an unchanged file and its version as they are. Both go with the
-- volume (`ON DELETE CASCADE`).
SET lock_timeout = '5s';

-- `sync_as` is the principal whose right to read the secret a timer's sync uses. A sync holds the lease
-- (`lease_holder`, `lease_until`), so only one runs at a time. `failures` counts the failures since the last
-- success; `last_error_code` is a `KRISHIV_*` error class, never a message.
CREATE TABLE volume_git_syncs (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    volume_id uuid NOT NULL,
    sync_as uuid NOT NULL,
    lease_holder uuid,
    lease_until timestamptz,
    last_attempt_at timestamptz,
    last_error_code text,
    last_synced_at timestamptz,
    last_commit text,
    failures integer NOT NULL DEFAULT 0 CHECK (failures >= 0),
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    created_by uuid NOT NULL,
    version bigint NOT NULL DEFAULT 1,
    PRIMARY KEY (org_id, workspace_id, volume_id),
    FOREIGN KEY (org_id, workspace_id, volume_id) REFERENCES volumes (org_id, workspace_id, object_id)
        ON DELETE CASCADE,
    CHECK ((lease_holder IS NULL) = (lease_until IS NULL)),
    CHECK ((last_synced_at IS NULL) = (last_commit IS NULL))
);
SELECT tenancy_apply('volume_git_syncs', 'workspace');

CREATE TABLE volume_git_paths (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    volume_id uuid NOT NULL,
    path text NOT NULL,
    blob_id text NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    created_by uuid NOT NULL,
    version bigint NOT NULL DEFAULT 1,
    PRIMARY KEY (org_id, workspace_id, volume_id, path),
    FOREIGN KEY (org_id, workspace_id, volume_id) REFERENCES volumes (org_id, workspace_id, object_id)
        ON DELETE CASCADE,
    CHECK (path <> '' AND octet_length(path) <= 512),
    CHECK (blob_id <> '')
);
SELECT tenancy_apply('volume_git_paths', 'workspace');
