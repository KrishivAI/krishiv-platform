-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv authors
-- CT-T5 (CAT-D1): volumes and the files in them, : `volumes` (the kind table of a `volume` object), `volume_files`
-- (one row per file id), `file_write_handles` (one per write) and `file_versions` (one per committed version,
-- rename and delete).
--
-- Every row carries the tenancy columns and `created_at`, `updated_at`, `created_by`, `version`; a key to the parent
-- includes the tenancy columns and goes with it (`ON DELETE CASCADE`): the trash's purge, which has removed the
-- volume's bytes first, deletes the object. `created_by` is null where no principal made the row (a file or a
-- version found at the store: an adopted outside write, the version keeper's). A version token is a random id, never
-- an order; `version_seq` is the order. Store times are the transaction's `clock_timestamp()`.
SET lock_timeout = '5s';

-- A volume's own row. `kind` is the volume's; `object_kind` pins the object it hangs on.
CREATE TABLE volumes (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    object_id uuid NOT NULL,
    object_kind text NOT NULL DEFAULT 'volume' CHECK (object_kind = 'volume'),
    kind text NOT NULL CHECK (kind IN ('managed', 'external', 'git')),
    location text NOT NULL,
    versions boolean NOT NULL DEFAULT false,
    git jsonb,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    created_by uuid NOT NULL,
    version bigint NOT NULL DEFAULT 1,
    PRIMARY KEY (org_id, workspace_id, object_id),
    FOREIGN KEY (org_id, workspace_id, object_id, object_kind) REFERENCES objects (org_id, workspace_id, id, kind)
        ON DELETE CASCADE,
    CHECK (location <> ''),
    CHECK ((kind = 'git') = (git IS NOT NULL)),
    CHECK (git IS NULL OR jsonb_typeof(git) = 'object')
);
SELECT tenancy_apply('volumes', 'workspace');

-- A file. The row is made with the first handle for its path, with no head (`version_seq` 0): no list or read shows
-- it until a commit gives it one, and the live path's one row decides between two first writes. `head_object` is
-- the store key of the current bytes: the staging key until the copy worker has copied them to the path. A delete
-- leaves the head and the versions (section 5.4.4) and frees the path; `delete_done` is its store step.
CREATE TABLE volume_files (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    id uuid NOT NULL,
    volume_id uuid NOT NULL,
    path text NOT NULL,
    version_token uuid NOT NULL,
    version_seq bigint NOT NULL DEFAULT 0 CHECK (version_seq >= 0),
    head_object text,
    head_written_by uuid,
    head_kept boolean NOT NULL DEFAULT true,
    copied_etag text,
    copied_version_id text,
    size bigint CHECK (size >= 0),
    outside_write_at timestamptz,
    deleted_at timestamptz,
    deleted_by_operation uuid,
    delete_done boolean NOT NULL DEFAULT false,
    keeper_made boolean NOT NULL DEFAULT false,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    created_by uuid,
    version bigint NOT NULL DEFAULT 1,
    PRIMARY KEY (org_id, workspace_id, id),
    FOREIGN KEY (org_id, workspace_id, volume_id) REFERENCES volumes (org_id, workspace_id, object_id)
        ON DELETE CASCADE,
    -- The path check's length (section 5.4.4); its segments are checked in Rust (`volumes::path`).
    CHECK (path <> '' AND octet_length(path) <= 512),
    CHECK (head_object IS NULL OR version_seq > 0),
    CHECK ((head_object IS NULL) = (size IS NULL)),
    CHECK (copied_version_id IS NULL OR copied_etag IS NOT NULL),
    CHECK (deleted_at IS NOT NULL OR (NOT delete_done AND deleted_by_operation IS NULL))
);
CREATE UNIQUE INDEX volume_files_live_path ON volume_files (org_id, workspace_id, volume_id, path)
    WHERE deleted_at IS NULL;
-- A volume's files by path, live or deleted: the volume's key check, a path's deleted rows (an undelete's list).
CREATE INDEX volume_files_volume ON volume_files (org_id, workspace_id, volume_id, path);
SELECT tenancy_apply('volume_files', 'workspace');

-- One write (section 5.4.2): the bytes go to `staging_key`, then the commit, checked against `expires_at` with
-- `clock_timestamp()` in its own transaction, makes them the head. `if_version` is the token the write replaces.
CREATE TABLE file_write_handles (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    id uuid NOT NULL,
    file_id uuid NOT NULL,
    principal_id uuid NOT NULL,
    if_version uuid NOT NULL,
    replace_head boolean NOT NULL DEFAULT false,
    presence_generation bigint,
    git_operation_id uuid,
    put_back boolean NOT NULL DEFAULT false,
    source_object text,
    staging_key text NOT NULL,
    -- The store's id of an upload in parts onto `staging_key` (section 5.4.3), set once it started: `:complete`,
    -- `:abort` and housekeeping's 24-hour abort name it (no key mode lists uploads).
    upload_id text,
    -- The kind of `principal_id`, recorded with `upload_id`: the 24-hour abort names the principal in its key
    -- request by its prefixed id (`usr_`, `sp_`; storage.md section 4.2). Only a person or a service principal
    -- uploads.
    principal_kind text CHECK (principal_kind IN ('person', 'service_principal')),
    staged_etag text,
    size bigint CHECK (size >= 0),
    expires_at timestamptz NOT NULL,
    state text NOT NULL DEFAULT 'open' CHECK (state IN ('open', 'committed', 'void')),
    ended_at timestamptz,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    created_by uuid NOT NULL,
    version bigint NOT NULL DEFAULT 1,
    PRIMARY KEY (org_id, workspace_id, id),
    FOREIGN KEY (org_id, workspace_id, file_id) REFERENCES volume_files (org_id, workspace_id, id)
        ON DELETE CASCADE,
    CHECK ((state = 'open') = (ended_at IS NULL)),
    CHECK ((state = 'committed') = (staged_etag IS NOT NULL)),
    CHECK ((staged_etag IS NULL) = (size IS NULL)),
    CHECK (upload_id IS NULL OR principal_kind IS NOT NULL)
);
-- A file's handles: its key check, the one statement that voids the older generations (section 5.4.2).
CREATE INDEX file_write_handles_file ON file_write_handles (org_id, workspace_id, file_id);
-- Housekeeping's sweep of uploads left open past their handle (section 5.4.3).
CREATE INDEX file_write_handles_open_uploads ON file_write_handles (org_id, workspace_id, expires_at)
    WHERE state = 'open' AND upload_id IS NOT NULL;
SELECT tenancy_apply('file_write_handles', 'workspace');

-- One committed version, rename or delete (section 5.4.2 step 3). `handle_id` has no foreign key: a handle is kept
-- 7 days, its version as long as the volume's rules say. `version_seq` is null only for an outside write the
-- version keeper found that no adoption saw.
CREATE TABLE file_versions (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    id uuid NOT NULL,
    file_id uuid NOT NULL,
    version_seq bigint CHECK (version_seq > 0),
    kind text NOT NULL CHECK (kind IN ('save', 'rename', 'outside', 'delete')),
    handle_id uuid,
    git_operation_id uuid,
    kept boolean NOT NULL,
    state text NOT NULL CHECK (state IN ('pending', 'copied', 'skipped', 'in_versions')),
    store_key text NOT NULL,
    source_key text,
    copied_etag text,
    store_version_id text,
    checksum text,
    versions_key text,
    keeper_seen_at timestamptz,
    keeper_decided_at timestamptz,
    left_etag text,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    created_by uuid,
    version bigint NOT NULL DEFAULT 1,
    PRIMARY KEY (org_id, workspace_id, id),
    FOREIGN KEY (org_id, workspace_id, file_id) REFERENCES volume_files (org_id, workspace_id, id)
        ON DELETE CASCADE,
    CHECK (version_seq IS NOT NULL OR kind = 'outside'),
    CHECK ((kind = 'save') = (handle_id IS NOT NULL)),
    CHECK ((kind = 'rename') = (source_key IS NOT NULL)),
    CHECK (kind <> 'rename' OR NOT kept),
    CHECK (left_etag IS NULL OR kind = 'delete')
);
CREATE UNIQUE INDEX file_versions_seq ON file_versions (org_id, workspace_id, file_id, version_seq);
CREATE UNIQUE INDEX file_versions_stored ON file_versions (org_id, workspace_id, store_key, store_version_id)
    WHERE store_version_id IS NOT NULL;
SELECT tenancy_apply('file_versions', 'workspace');
