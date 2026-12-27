-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
-- Git working copies: a person's copy of a repository in their own files, its operations, the paths an operation
-- wrote, and the conflicts of a pull. No table holds a file's content, a commit message or a credential: a path, a
-- size and a hash only.
--
-- The persons, the secrets, the files and the sandboxes belong to other modules: their ids are kept without a
-- foreign key.
--
-- Lock order, everywhere: the copy's row FOR UPDATE, then its operation, then write handles and files. The start of
-- an operation, a folder's move, a resolve and a delete take the copy's row first and only then look for a live
-- operation.
SET lock_timeout = '5s';

-- A person's working copy. This row is the lock of everything that changes the copy. A merge that waits for its
-- conflicts to be settled is the three columns `merge_operation_id` (the pull), `theirs` and `pre_pull_head`.
CREATE TABLE git_copies (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    id uuid NOT NULL,
    person_id uuid NOT NULL,
    repo_url text NOT NULL CHECK (repo_url ~ '^https://[^@?#]+$' AND octet_length(repo_url) <= 2048),
    branch text NOT NULL CHECK (octet_length(branch) BETWEEN 1 AND 255),
    folder text NOT NULL CHECK (octet_length(folder) BETWEEN 1 AND 100 AND folder !~ '/' AND folder NOT IN ('.', '..')),
    secret_id uuid NOT NULL,
    head text CHECK (head ~ '^([0-9a-f]{40}|[0-9a-f]{64})$'),
    ahead integer CHECK (ahead >= 0),
    behind integer CHECK (behind >= 0),
    changes jsonb NOT NULL DEFAULT '[]' CHECK (jsonb_typeof(changes) = 'array'),
    changes_total integer NOT NULL DEFAULT 0 CHECK (changes_total >= jsonb_array_length(changes)),
    status_at timestamptz,
    merge_operation_id uuid,
    theirs text CHECK (theirs ~ '^([0-9a-f]{40}|[0-9a-f]{64})$'),
    pre_pull_head text CHECK (pre_pull_head ~ '^([0-9a-f]{40}|[0-9a-f]{64})$'),
    repository_key text CHECK (octet_length(repository_key) BETWEEN 1 AND 1024),
    created_at timestamptz NOT NULL DEFAULT now(),
    version bigint NOT NULL DEFAULT 1 CHECK (version > 0),
    PRIMARY KEY (org_id, workspace_id, id),
    UNIQUE (org_id, workspace_id, person_id, folder),
    FOREIGN KEY (org_id, workspace_id) REFERENCES workspaces (org_id, id),
    CHECK ((merge_operation_id IS NULL) = (theirs IS NULL) AND (theirs IS NULL) = (pre_pull_head IS NULL))
);
SELECT tenancy_apply('git_copies', 'workspace');

-- One operation of a copy. At most one is queued or running. `put_back_pending`: it was lost and what it wrote is
-- still to be put back; the next one waits for that.
CREATE TABLE git_operations (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    id uuid NOT NULL,
    copy_id uuid NOT NULL,
    kind text NOT NULL CHECK (kind IN ('clone', 'status', 'pull', 'commit', 'push', 'checkout', 'discard', 'abort_merge')),
    state text NOT NULL DEFAULT 'queued' CHECK (state IN ('queued', 'running', 'done', 'failed')),
    sandbox_id uuid,
    lease_until timestamptz,
    put_back_pending boolean NOT NULL DEFAULT false,
    error jsonb CHECK (jsonb_typeof(error) = 'object'),
    started_at timestamptz NOT NULL DEFAULT now(),
    ended_at timestamptz,
    PRIMARY KEY (org_id, workspace_id, id),
    FOREIGN KEY (org_id, workspace_id, copy_id) REFERENCES git_copies (org_id, workspace_id, id) ON DELETE CASCADE,
    CHECK (state <> 'running' OR lease_until IS NOT NULL),
    CHECK ((state IN ('done', 'failed')) = (ended_at IS NOT NULL)),
    CHECK ((state = 'failed') = (error IS NOT NULL)),
    CHECK (NOT put_back_pending OR state = 'failed')
);
CREATE UNIQUE INDEX git_operations_live ON git_operations (org_id, workspace_id, copy_id)
    WHERE state IN ('queued', 'running');
CREATE INDEX git_operations_of_copy ON git_operations (org_id, workspace_id, copy_id, started_at DESC);
CREATE INDEX git_operations_ended ON git_operations (ended_at) WHERE ended_at IS NOT NULL;
-- Across organizations, housekeeping reads only what finds the workspaces with an old operation; it deletes inside
-- each workspace.
SELECT tenancy_apply('git_operations', 'workspace',
                     xorg_select => ARRAY['org_id', 'workspace_id', 'state', 'started_at', 'ended_at',
                                          'put_back_pending']);

-- What a path of the work tree was before an operation first wrote it: the first record wins. Kept until the copy's
-- next operation starts. No `version_seq`: the path had no file.
CREATE TABLE git_operation_paths (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    operation_id uuid NOT NULL,
    path text NOT NULL CHECK (octet_length(path) BETWEEN 1 AND 1024),
    file_id uuid,
    version_seq bigint CHECK (version_seq > 0),
    outcome text CHECK (outcome IN ('put_back', 'kept', 'recovered')),
    recovered text CHECK (octet_length(recovered) BETWEEN 1 AND 1024),
    PRIMARY KEY (org_id, workspace_id, operation_id, path),
    FOREIGN KEY (org_id, workspace_id, operation_id) REFERENCES git_operations (org_id, workspace_id, id)
        ON DELETE CASCADE,
    CHECK (version_seq IS NULL OR file_id IS NOT NULL),
    CHECK ((recovered IS NOT NULL) = (outcome IS NOT DISTINCT FROM 'recovered'))
);
SELECT tenancy_apply('git_operation_paths', 'workspace');

-- A conflicted path of the copy's merge. A side without a size is absent: that side deleted the file. `n` names the
-- sides' objects, which never carry the path.
CREATE TABLE git_conflicts (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    copy_id uuid NOT NULL,
    n integer NOT NULL CHECK (n > 0),
    path text NOT NULL CHECK (octet_length(path) BETWEEN 1 AND 1024),
    mine_size bigint CHECK (mine_size >= 0),
    mine_hash bytea CHECK (octet_length(mine_hash) = 32),
    theirs_size bigint CHECK (theirs_size >= 0),
    theirs_hash bytea CHECK (octet_length(theirs_hash) = 32),
    state text NOT NULL DEFAULT 'unsettled' CHECK (state IN ('unsettled', 'mine', 'theirs', 'edited')),
    PRIMARY KEY (org_id, workspace_id, copy_id, n),
    UNIQUE (org_id, workspace_id, copy_id, path),
    FOREIGN KEY (org_id, workspace_id, copy_id) REFERENCES git_copies (org_id, workspace_id, id) ON DELETE CASCADE,
    CHECK ((mine_size IS NULL) = (mine_hash IS NULL) AND (theirs_size IS NULL) = (theirs_hash IS NULL)),
    CHECK (mine_size IS NOT NULL OR theirs_size IS NOT NULL)
);
SELECT tenancy_apply('git_conflicts', 'workspace');
