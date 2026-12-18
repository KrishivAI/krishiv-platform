-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
-- The sandbox manager's tables: `sandboxes`, one row per sandbox, written before anything is made on a backend, and
-- `sandbox_intervals`, its metered time.
--
-- Two leases, not to be confused. `lease_until` is the caller's: who asked for the sandbox keeps it, and a lapsed one
-- ends the sandbox. `claim_*` is the manager's own: the one manager that works on the row now. Every write of a pass
-- is made in a transaction that locks the row and checks `claim_owner` and `claim_epoch`, so a manager that stalled
-- past its claim writes nothing.
--
-- A `requested` row is claimed from its insert by the manager that took the request, because the secrets and the
-- bootstrap credential are in that process only and never in a row. Another manager that gets to claim such a row
-- knows that the first one is gone: it never creates, it marks the row `failed` and destroys by id.
--
-- The loop runs as the cross-organization role: with no holder set it reads every organization's rows and writes
-- nothing; it claims and writes one sandbox at a time under that sandbox's settings. The orphan sweep reads the same
-- way. Its write grants are the lines below, each an entry of the testkit catalog check's `XORG_GRANTS`.
SET lock_timeout = '5s';

CREATE TABLE sandboxes (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    id uuid NOT NULL,
    profile text NOT NULL CHECK (profile IN ('session', 'task')),
    -- The principal it runs as.
    owner_principal_id uuid NOT NULL,
    -- The feature that asked and its object, as the caller gave them: a repeated create must bring the same.
    requested_by jsonb NOT NULL CHECK (jsonb_typeof(requested_by) = 'object'),
    compute_id uuid,
    cpu_millis bigint NOT NULL CHECK (cpu_millis > 0),
    memory_bytes bigint NOT NULL CHECK (memory_bytes > 0),
    disk_bytes bigint NOT NULL CHECK (disk_bytes > 0),
    -- The outbound policy it was made with.
    network_policy jsonb NOT NULL CHECK (jsonb_typeof(network_policy) = 'object'),

    state text NOT NULL DEFAULT 'requested'
        CHECK (state IN ('requested', 'starting', 'running', 'stopping', 'destroyed', 'refused', 'failed')),
    state_since timestamptz NOT NULL DEFAULT now(),
    stop_reason text
        CHECK (stop_reason IN ('idle', 'lifetime', 'deadline', 'lease', 'owner', 'admin', 'backend_lost')),
    -- Why it was refused or did not start: an error class and a text for a person.
    problem_class text CHECK (problem_class ~ '^KRISHIV_[A-Z_]+$'),
    problem text CHECK (char_length(problem) <= 2000),
    -- How its code ended, as the backend recorded it. No value on an ended sandbox: nothing recorded it.
    end_kind text CHECK (end_kind IN ('exited', 'signalled', 'out_of_memory', 'deadline', 'unknown')),
    end_value integer,
    finished_at timestamptz,

    -- Set before the backend is asked, so that a row says where something may have been left.
    backend text,
    backend_ref jsonb CHECK (jsonb_typeof(backend_ref) = 'object'),
    channel_endpoint text,
    isolation text CHECK (isolation IN ('none', 'process', 'gvisor', 'microvm', 'vm')),
    spec_hash text CHECK (spec_hash ~ '^[0-9a-f]{64}$'),
    -- The install key its control credential is derived with. The credential itself is stored nowhere.
    control_key_id uuid,
    -- `local-process` with a range of users: the sandbox's own user, held until none of its processes is left.
    -- No unique index: it would span organizations. Whoever hands a user out takes one install-wide lock for it, as
    -- `compute_members.local_uid` does.
    local_uid bigint CHECK (local_uid > 0),

    lease_until timestamptz NOT NULL,
    last_keep_at timestamptz,
    last_activity_at timestamptz NOT NULL DEFAULT now(),
    idle_limit_s integer CHECK (idle_limit_s > 0),
    hard_limit_at timestamptz NOT NULL,
    -- The hard limit is the caller's deadline, not the profile's.
    hard_limit_is_deadline boolean NOT NULL DEFAULT false,

    -- When a manager next looks at the row. A request that cannot wait (a stop) sets it to now.
    check_at timestamptz NOT NULL DEFAULT now(),
    claim_owner uuid,
    claim_until timestamptz,
    claim_epoch bigint NOT NULL DEFAULT 0 CHECK (claim_epoch >= 0),
    version bigint NOT NULL DEFAULT 1 CHECK (version > 0),
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (org_id, workspace_id, id),
    FOREIGN KEY (org_id, workspace_id) REFERENCES workspaces (org_id, id),
    CHECK ((claim_owner IS NULL) = (claim_until IS NULL)),
    CHECK ((problem_class IS NULL) = (problem IS NULL)),
    CHECK (state NOT IN ('refused', 'failed') OR problem_class IS NOT NULL),
    CHECK (state NOT IN ('starting', 'running') OR (backend IS NOT NULL AND backend_ref IS NOT NULL
        AND channel_endpoint IS NOT NULL AND spec_hash IS NOT NULL AND control_key_id IS NOT NULL)),
    -- Only these two ends have a number.
    CHECK ((end_value IS NOT NULL) = (coalesce(end_kind, '') IN ('exited', 'signalled')))
);
-- An id is one sandbox on the whole install: the backend's objects carry it, and the sweep looks a row up by it.
CREATE UNIQUE INDEX sandboxes_id ON sandboxes (id);
-- What the loop reads: every sandbox that is not over.
CREATE INDEX sandboxes_live ON sandboxes (check_at) WHERE state NOT IN ('destroyed', 'refused');
CREATE INDEX sandboxes_owner ON sandboxes (org_id, owner_principal_id)
    WHERE state NOT IN ('destroyed', 'refused');
SELECT tenancy_apply('sandboxes', 'workspace');

-- History: it outlives the sandbox's row, so it names it without a foreign key.
CREATE TABLE sandbox_intervals (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    sandbox_id uuid NOT NULL,
    profile text NOT NULL,
    cpu_millis bigint NOT NULL,
    memory_bytes bigint NOT NULL,
    disk_bytes bigint NOT NULL,
    started_at timestamptz NOT NULL,
    ended_at timestamptz,
    PRIMARY KEY (org_id, workspace_id, sandbox_id, started_at),
    FOREIGN KEY (org_id, workspace_id) REFERENCES workspaces (org_id, id),
    CHECK (ended_at >= started_at)
);
-- One open interval a sandbox.
CREATE UNIQUE INDEX sandbox_intervals_open ON sandbox_intervals (org_id, workspace_id, sandbox_id)
    WHERE ended_at IS NULL;
SELECT tenancy_apply('sandbox_intervals', 'workspace');

-- The manager's loop: what a pass writes on the sandbox it claimed.
GRANT UPDATE (state, state_since, stop_reason, problem_class, problem, end_kind, end_value, finished_at, backend,
              backend_ref, channel_endpoint, isolation, spec_hash, control_key_id, local_uid, last_activity_at,
              check_at, claim_owner, claim_until, claim_epoch, version, updated_at) ON sandboxes TO krishiv_platform_xorg;
-- The meter, opened and closed in the sandbox's fenced transaction.
GRANT INSERT ON sandbox_intervals TO krishiv_platform_xorg;
GRANT UPDATE (ended_at) ON sandbox_intervals TO krishiv_platform_xorg;
