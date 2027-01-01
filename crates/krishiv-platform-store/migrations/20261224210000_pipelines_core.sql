-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
--
-- Pipelines: the pipeline, its saved versions, their files, and the storage folders pipelines own.
--
-- States, modes and sources are open text without a CHECK: a rolling upgrade writes a word the older program does not
-- know. The tables of runs, events and triggers come with the programs that write them.

SET lock_timeout = '5s';

CREATE TABLE pipelines (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    id uuid NOT NULL,
    name text NOT NULL,
    name_key text NOT NULL,
    description text NOT NULL DEFAULT '',
    -- `console`, or `project:<id>` for a pipeline that a deployed project manages.
    managed_by text NOT NULL DEFAULT 'console',
    -- `triggered` or `continuous`.
    mode text NOT NULL DEFAULT 'triggered',
    owner_principal uuid NOT NULL,
    compute_id uuid,
    -- The `storage` of the project file in its canonical form: the pipeline's identity, here and in the engine.
    storage_uri text NOT NULL,
    -- What the engine calls the pipeline: absent until its first deploy.
    engine_pipeline_id uuid,
    -- `active`, `paused`, `stopped` or `awaiting_owner`: absent until its first deploy.
    engine_state text,
    current_version_id uuid NOT NULL,
    created_by uuid NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    deleted_at timestamptz,
    deleted_by uuid,
    version bigint NOT NULL DEFAULT 1,
    PRIMARY KEY (org_id, workspace_id, id),
    FOREIGN KEY (org_id, workspace_id) REFERENCES workspaces (org_id, id)
);
-- A deleted pipeline gives its name back; it keeps its folder (`pipeline_storage_claims`).
CREATE UNIQUE INDEX pipelines_live_name ON pipelines (org_id, workspace_id, name_key) WHERE deleted_at IS NULL;
CREATE UNIQUE INDEX pipelines_engine_id ON pipelines (org_id, workspace_id, engine_pipeline_id) WHERE engine_pipeline_id IS NOT NULL;
CREATE INDEX pipelines_newest ON pipelines (org_id, workspace_id, created_at DESC, id DESC);
SELECT tenancy_apply('pipelines', 'workspace');

-- Every save makes one. Its files and settings never change; a deploy moves its state.
CREATE TABLE pipeline_versions (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    id uuid NOT NULL,
    pipeline_id uuid NOT NULL,
    number integer NOT NULL CHECK (number > 0),
    -- `saved`, then `pending`, `needs_decision`, `live`, `superseded`, `failed` or `diverged`.
    state text NOT NULL DEFAULT 'saved',
    -- An array of {path, hash, size}, ordered by path; the bytes are in `pipeline_files`.
    files jsonb NOT NULL CHECK (jsonb_typeof(files) = 'array'),
    -- `console`, `api`, or `rath:<project>@<version>`.
    source text NOT NULL,
    engine_version text,
    parent_engine_version text,
    graph_fingerprint text,
    plan jsonb,
    decisions jsonb,
    created_by uuid NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (org_id, workspace_id, id),
    UNIQUE (org_id, workspace_id, pipeline_id, number),
    FOREIGN KEY (org_id, workspace_id, pipeline_id) REFERENCES pipelines (org_id, workspace_id, id) ON DELETE CASCADE
);
CREATE UNIQUE INDEX pipeline_versions_live ON pipeline_versions (org_id, workspace_id, pipeline_id)
    WHERE state = 'live';
CREATE UNIQUE INDEX pipeline_versions_pending ON pipeline_versions (org_id, workspace_id, pipeline_id)
    WHERE state = 'pending';
SELECT tenancy_apply('pipeline_versions', 'workspace');

ALTER TABLE pipelines
    ADD FOREIGN KEY (org_id, workspace_id, current_version_id)
    REFERENCES pipeline_versions (org_id, workspace_id, id) DEFERRABLE INITIALLY DEFERRED;

-- The bytes of the versions' files, each once per workspace by its SHA-256.
CREATE TABLE pipeline_files (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    hash bytea NOT NULL CHECK (octet_length(hash) = 32),
    bytes bytea NOT NULL CHECK (octet_length(bytes) <= 10485760),
    size bigint NOT NULL CHECK (size = octet_length(bytes)),
    stored_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (org_id, workspace_id, hash),
    FOREIGN KEY (org_id, workspace_id) REFERENCES workspaces (org_id, id)
);
SELECT tenancy_apply('pipeline_files', 'workspace');

-- The folder each pipeline owns. It is the organization's, so that two workspaces cannot take one folder. A deleted
-- pipeline keeps its row: the engine's state is still in the folder. That no folder lies in another is checked by the
-- writer, under an advisory lock of the organization. The column is `pipeline_workspace_id`: in an organization table a
-- `NOT NULL workspace_id` reads as a workspace table made by mistake (the catalog check), as in `workspace_old_names`.
CREATE TABLE pipeline_storage_claims (
    org_id uuid NOT NULL,
    storage_uri text NOT NULL,
    pipeline_workspace_id uuid NOT NULL,
    pipeline_id uuid NOT NULL,
    claimed_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (org_id, storage_uri),
    UNIQUE (org_id, pipeline_workspace_id, pipeline_id),
    FOREIGN KEY (org_id, pipeline_workspace_id, pipeline_id) REFERENCES pipelines (org_id, workspace_id, id) ON DELETE CASCADE
);
SELECT tenancy_apply('pipeline_storage_claims', 'organization');
