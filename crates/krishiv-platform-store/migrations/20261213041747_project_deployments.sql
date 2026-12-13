-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv authors
-- Project deployments (AG-1): what `krishiv plan`, `deploy` and `rollback` keep. A project has target names, a
-- target name has one shared row or one row for each person, and a row has plans and deployments.
--
-- Lock order, everywhere: the project's row, the name's row, the target's row, then `project_storage`'s.
SET lock_timeout = '5s';

-- One row a workspace, made by the first request that stores something. Its lock covers every change of what is
-- stored or charged; it holds no count, so no count can be wrong.
CREATE TABLE project_storage (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (org_id, workspace_id),
    FOREIGN KEY (org_id, workspace_id) REFERENCES workspaces (org_id, id)
);
SELECT tenancy_apply('project_storage', 'workspace');

-- The bytes of bundles (tars, never unpacked here) and of resolved resource sets (JSON), each once by its SHA-256.
CREATE TABLE project_blobs (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    hash bytea NOT NULL CHECK (octet_length(hash) = 32),
    bytes bytea NOT NULL CHECK (octet_length(bytes) <= 2097152),
    size bigint NOT NULL CHECK (size = octet_length(bytes)),
    stored_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (org_id, workspace_id, hash),
    FOREIGN KEY (org_id, workspace_id) REFERENCES workspaces (org_id, id)
);
SELECT tenancy_apply('project_blobs', 'workspace');

CREATE TABLE projects (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    id uuid NOT NULL,
    name text NOT NULL CHECK (name ~ '^[a-z][a-z0-9-]{0,62}$'),
    created_by uuid NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (org_id, workspace_id, id),
    UNIQUE (org_id, workspace_id, name),
    FOREIGN KEY (org_id, workspace_id) REFERENCES workspaces (org_id, id)
);
SELECT tenancy_apply('projects', 'workspace');

CREATE TABLE project_target_names (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    id uuid NOT NULL,
    project_id uuid NOT NULL,
    name text NOT NULL CHECK (name ~ '^[a-z][a-z0-9-]{0,62}$'),
    per_person boolean NOT NULL,
    created_by uuid NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (org_id, workspace_id, id),
    UNIQUE (org_id, workspace_id, project_id, name),
    -- What a target's row refers to, so that it cannot be shared under a per-person name or the other way round.
    UNIQUE (org_id, workspace_id, id, per_person),
    FOREIGN KEY (org_id, workspace_id, project_id) REFERENCES projects (org_id, workspace_id, id)
);
SELECT tenancy_apply('project_target_names', 'workspace');

CREATE TABLE project_targets (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    id uuid NOT NULL,
    target_name_id uuid NOT NULL,
    per_person boolean NOT NULL,
    -- Null for a shared target. A per-person row is its person's and never changes hands.
    person_id uuid,
    owner_id uuid NOT NULL,
    current_deployment_id uuid,
    -- When the admins were told that the owner is not active; null while the owner is.
    owner_gone_told_at timestamptz,
    created_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (org_id, workspace_id, id),
    UNIQUE NULLS NOT DISTINCT (org_id, workspace_id, target_name_id, person_id),
    CHECK (per_person = (person_id IS NOT NULL)),
    CHECK (person_id IS NULL OR person_id = owner_id),
    FOREIGN KEY (org_id, workspace_id, target_name_id, per_person)
        REFERENCES project_target_names (org_id, workspace_id, id, per_person),
    FOREIGN KEY (org_id, person_id) REFERENCES principals (org_id, id),
    FOREIGN KEY (org_id, owner_id) REFERENCES principals (org_id, id)
);
SELECT tenancy_apply('project_targets', 'workspace');

-- What a person's names end in on a per-person target. Made once, the same in every project, never changed.
CREATE TABLE project_suffixes (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    person_id uuid NOT NULL,
    suffix text NOT NULL CHECK (suffix ~ '^[a-z][a-z0-9]{0,15}$'),
    PRIMARY KEY (org_id, workspace_id, person_id),
    UNIQUE (org_id, workspace_id, suffix),
    FOREIGN KEY (org_id, workspace_id) REFERENCES workspaces (org_id, id),
    FOREIGN KEY (org_id, person_id) REFERENCES principals (org_id, id)
);
SELECT tenancy_apply('project_suffixes', 'workspace');

-- One person's upload. It names the project by name, because the first plan makes the project.
CREATE TABLE project_bundles (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    id uuid NOT NULL,
    project_name text NOT NULL CHECK (project_name ~ '^[a-z][a-z0-9-]{0,62}$'),
    uploaded_by uuid NOT NULL,
    hash bytea NOT NULL,
    uploaded_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (org_id, workspace_id, id),
    UNIQUE (org_id, workspace_id, project_name, uploaded_by, hash),
    FOREIGN KEY (org_id, workspace_id, hash) REFERENCES project_blobs (org_id, workspace_id, hash),
    FOREIGN KEY (org_id, uploaded_by) REFERENCES principals (org_id, id)
);
CREATE INDEX project_bundles_hash ON project_bundles (org_id, workspace_id, hash);
SELECT tenancy_apply('project_bundles', 'workspace');

CREATE TABLE project_deployments (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    id uuid NOT NULL,
    target_id uuid NOT NULL,
    -- No foreign key to `project_blobs`: the hashes stay after the bytes went.
    bundle_hash bytea NOT NULL CHECK (octet_length(bundle_hash) = 32),
    resolved_hash bytea NOT NULL CHECK (octet_length(resolved_hash) = 32),
    -- `held`: it holds both and its deployer is charged. `uncharged`: it gave up its charge and keeps them only as
    -- long as something else does. `lost`: for good, also when the same files are uploaded again.
    storage text NOT NULL DEFAULT 'held' CHECK (storage IN ('held', 'uncharged', 'lost')),
    run_as uuid,
    -- Neither is a foreign key: history is cut at its old end, and a row still says what it followed.
    previous_deployment_id uuid,
    rollback_to_id uuid,
    outcome text NOT NULL DEFAULT 'applying' CHECK (outcome IN ('applying', 'done', 'partial', 'cancelled')),
    deployed_by uuid NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    ended_at timestamptz,
    cancel_asked_at timestamptz,
    lease_number bigint NOT NULL DEFAULT 0,
    lease_holder uuid,
    lease_until timestamptz,
    PRIMARY KEY (org_id, workspace_id, id),
    UNIQUE (org_id, workspace_id, target_id, id),
    CHECK ((outcome = 'applying') = (ended_at IS NULL)),
    CHECK ((lease_holder IS NULL) = (lease_until IS NULL)),
    FOREIGN KEY (org_id, workspace_id, target_id) REFERENCES project_targets (org_id, workspace_id, id)
        ON DELETE CASCADE,
    FOREIGN KEY (org_id, deployed_by) REFERENCES principals (org_id, id)
);
CREATE UNIQUE INDEX project_deployments_one_applying ON project_deployments (org_id, workspace_id, target_id)
    WHERE outcome = 'applying';
CREATE INDEX project_deployments_newest ON project_deployments (org_id, workspace_id, target_id, created_at DESC, id DESC);
SELECT tenancy_apply('project_deployments', 'workspace');

-- The current deployment is one of the target's own.
ALTER TABLE project_targets ADD FOREIGN KEY (org_id, workspace_id, id, current_deployment_id)
    REFERENCES project_deployments (org_id, workspace_id, target_id, id);

CREATE TABLE project_plans (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    id uuid NOT NULL,
    target_id uuid NOT NULL,
    base_deployment_id uuid,
    -- The bytes it needs. A plan of a project holds the resolved set; a rollback plan holds nothing, the deployment
    -- it goes back to does. Whoever takes a blob removes the plans that need it first.
    bundle_hash bytea NOT NULL,
    resolved_hash bytea NOT NULL,
    rollback_to_id uuid,
    run_as uuid,
    -- Each change with the managed version of its object, and the drift that was shown.
    changes jsonb NOT NULL,
    drift jsonb NOT NULL,
    made_by uuid NOT NULL,
    made_at timestamptz NOT NULL DEFAULT now(),
    expires_at timestamptz NOT NULL,
    PRIMARY KEY (org_id, workspace_id, id),
    FOREIGN KEY (org_id, workspace_id, target_id) REFERENCES project_targets (org_id, workspace_id, id)
        ON DELETE CASCADE,
    FOREIGN KEY (org_id, workspace_id, bundle_hash) REFERENCES project_blobs (org_id, workspace_id, hash),
    FOREIGN KEY (org_id, workspace_id, resolved_hash) REFERENCES project_blobs (org_id, workspace_id, hash),
    FOREIGN KEY (org_id, made_by) REFERENCES principals (org_id, id)
);
CREATE INDEX project_plans_target ON project_plans (org_id, workspace_id, target_id, made_at);
CREATE INDEX project_plans_bundle ON project_plans (org_id, workspace_id, bundle_hash);
CREATE INDEX project_plans_resolved ON project_plans (org_id, workspace_id, resolved_hash);
SELECT tenancy_apply('project_plans', 'workspace');

CREATE TABLE project_deployment_resources (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    deployment_id uuid NOT NULL,
    address text NOT NULL CHECK (octet_length(address) <= 512),
    -- The order in which the loop takes them.
    turn integer NOT NULL CHECK (turn >= 0),
    action text NOT NULL CHECK (action IN ('create', 'update', 'delete')),
    -- Chosen before the first try of a create, so that a retry knows what it made.
    object_id uuid,
    -- The managed version the plan saw, and the drift it showed.
    seen_version text NOT NULL,
    drift jsonb NOT NULL,
    state text NOT NULL DEFAULT 'pending' CHECK (state IN ('pending', 'done', 'failed', 'not_run')),
    attempts smallint NOT NULL DEFAULT 0 CHECK (attempts >= 0),
    error_class text,
    error_message text,
    PRIMARY KEY (org_id, workspace_id, deployment_id, address),
    UNIQUE (org_id, workspace_id, deployment_id, turn),
    CHECK ((state = 'failed') = (error_class IS NOT NULL)),
    CHECK ((error_class IS NULL) = (error_message IS NULL)),
    FOREIGN KEY (org_id, workspace_id, deployment_id) REFERENCES project_deployments (org_id, workspace_id, id)
        ON DELETE CASCADE
);
SELECT tenancy_apply('project_deployment_resources', 'workspace');

-- An object belongs to one target at most. No cascade from the target: each object is released on its own, with its
-- own audit record, before the target can go.
CREATE TABLE managed_objects (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    object_kind text NOT NULL CHECK (object_kind IN ('schema', 'table', 'compute', 'secret', 'job')),
    object_id uuid NOT NULL,
    target_id uuid NOT NULL,
    address text NOT NULL CHECK (octet_length(address) <= 512),
    -- `kept`: a rollback's version does not declare it. It stays, every field can be edited, no deploy deletes it.
    hold text NOT NULL CHECK (hold IN ('declared', 'kept')),
    -- The managed fields as last applied, which drift is compared with.
    applied jsonb NOT NULL,
    PRIMARY KEY (org_id, workspace_id, object_kind, object_id),
    UNIQUE (org_id, workspace_id, target_id, address),
    FOREIGN KEY (org_id, workspace_id, target_id) REFERENCES project_targets (org_id, workspace_id, id)
);
SELECT tenancy_apply('managed_objects', 'workspace');
