-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
-- The agents module's tables: an agent's own fields, its credentials and suspensions, its limits per workspace, the
-- workspace's defaults, proposals, and the business context agents read.
--
-- An agent is a row of `principals` with kind `agent`; `agents` holds what only an agent has. Whether it is suspended
-- is `principals.state = 'deactivated'` and nowhere else, because the access decision reads that column before any
-- grant. Admission to a workspace is the agent's `role_bindings` row, as for a service principal.
--
-- Deleting an agent removes these rows by cascade. Proposals and records keep its id and name and hold no key to it.
--
-- Kinds and states are open text with no CHECK: a later release may write a value this one only reads.
SET lock_timeout = '5s';

CREATE TABLE agents (
    org_id uuid NOT NULL,
    -- The principal's id.
    id uuid NOT NULL,
    -- The principal's name, folded: an agent's name is unique among the live agents of the organization.
    name_key text NOT NULL,
    -- A person or a team; the handler checks the kind. Never null: somebody answers for every agent.
    owner_id uuid NOT NULL,
    purpose text NOT NULL CHECK (char_length(purpose) BETWEEN 1 AND 500),
    -- What runs it, as its owner states it. Shown as stated, never trusted.
    software text CHECK (char_length(software) BETWEEN 1 AND 200),
    created_by uuid NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    -- Set by the delete; the row goes when the agent's last token has expired.
    deleted_at timestamptz,
    version bigint NOT NULL DEFAULT 1 CHECK (version > 0),
    PRIMARY KEY (org_id, id),
    FOREIGN KEY (org_id, id) REFERENCES principals (org_id, id) ON DELETE CASCADE,
    FOREIGN KEY (org_id, owner_id) REFERENCES principals (org_id, id)
);
CREATE UNIQUE INDEX agents_live_name ON agents (org_id, name_key) WHERE deleted_at IS NULL;
-- "Suspend the agents of this person" and "my agents".
CREATE INDEX agents_owner ON agents (org_id, owner_id);
SELECT tenancy_apply('agents', 'organization');

-- A client id and the SHA-256 of its secret. At most two live rows per agent, counted under a lock on the agent's row.
CREATE TABLE agent_credentials (
    org_id uuid NOT NULL,
    id uuid NOT NULL,
    agent_id uuid NOT NULL,
    client_id text NOT NULL,
    secret_hash bytea NOT NULL CHECK (octet_length(secret_hash) = 32),
    created_by uuid NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    expires_at timestamptz NOT NULL,
    last_used_at timestamptz,
    revoked_at timestamptz,
    PRIMARY KEY (org_id, id),
    FOREIGN KEY (org_id, agent_id) REFERENCES agents (org_id, id) ON DELETE CASCADE
);
CREATE UNIQUE INDEX agent_credentials_client ON agent_credentials (org_id, client_id);
CREATE INDEX agent_credentials_agent ON agent_credentials (org_id, agent_id);
SELECT tenancy_apply('agent_credentials', 'organization',
                     xorg_select => ARRAY['org_id', 'id', 'agent_id', 'expires_at']);

-- One row per suspension. The sweeper ends the agent's sessions until `tokens_end_at`.
CREATE TABLE agent_suspensions (
    org_id uuid NOT NULL,
    id uuid NOT NULL,
    agent_id uuid NOT NULL,
    -- `request`, `owner_deactivated` or `team_empty`.
    cause text NOT NULL,
    suspended_by uuid NOT NULL,
    reason text CHECK (char_length(reason) <= 500),
    suspended_at timestamptz NOT NULL DEFAULT now(),
    tokens_end_at timestamptz NOT NULL,
    resumed_at timestamptz,
    resumed_by uuid,
    PRIMARY KEY (org_id, id),
    FOREIGN KEY (org_id, agent_id) REFERENCES agents (org_id, id) ON DELETE CASCADE,
    CHECK ((resumed_at IS NULL) = (resumed_by IS NULL))
);
CREATE UNIQUE INDEX agent_suspensions_open ON agent_suspensions (org_id, agent_id) WHERE resumed_at IS NULL;
SELECT tenancy_apply('agent_suspensions', 'organization');

-- One agent's own limits in one workspace. A null limit is the workspace's default.
CREATE TABLE agent_workspace_limits (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    agent_id uuid NOT NULL,
    max_concurrent bigint CHECK (max_concurrent > 0),
    max_queued bigint CHECK (max_queued >= 0),
    per_query_memory_bytes bigint CHECK (per_query_memory_bytes > 0),
    agent_memory_bytes bigint CHECK (agent_memory_bytes > 0),
    scan_budget_bytes bigint CHECK (scan_budget_bytes > 0),
    scan_budget_period text,
    max_scan_bytes bigint CHECK (max_scan_bytes > 0),
    max_query_seconds bigint CHECK (max_query_seconds > 0),
    max_result_rows bigint CHECK (max_result_rows > 0),
    max_result_bytes bigint CHECK (max_result_bytes > 0),
    tool_calls_per_minute bigint CHECK (tool_calls_per_minute > 0),
    max_calls_at_once bigint CHECK (max_calls_at_once > 0),
    default_compute_id uuid,
    allow_trigger_run boolean NOT NULL DEFAULT false,
    set_by uuid NOT NULL,
    updated_at timestamptz NOT NULL DEFAULT now(),
    version bigint NOT NULL DEFAULT 1 CHECK (version > 0),
    PRIMARY KEY (org_id, workspace_id, agent_id),
    FOREIGN KEY (org_id, workspace_id) REFERENCES workspaces (org_id, id),
    FOREIGN KEY (org_id, agent_id) REFERENCES agents (org_id, id) ON DELETE CASCADE,
    FOREIGN KEY (org_id, workspace_id, default_compute_id) REFERENCES computes (org_id, workspace_id, id)
        ON DELETE SET NULL (default_compute_id),
    CHECK ((scan_budget_bytes IS NULL) = (scan_budget_period IS NULL))
);
SELECT tenancy_apply('agent_workspace_limits', 'workspace');

-- The workspace's defaults, beside its MCP compute. A null limit is the platform's default (the crate's `limits`).
ALTER TABLE workspace_agent_settings
    ADD COLUMN mcp_enabled boolean NOT NULL DEFAULT true,
    -- `on`, `metadata_only` or `off`.
    ADD COLUMN mcp_data_tools text NOT NULL DEFAULT 'on',
    ADD COLUMN approval_expiry_seconds bigint NOT NULL DEFAULT 86400 CHECK (approval_expiry_seconds > 0),
    ADD COLUMN person_tool_calls_per_minute bigint CHECK (person_tool_calls_per_minute > 0),
    ADD COLUMN person_max_calls_at_once bigint CHECK (person_max_calls_at_once > 0),
    ADD COLUMN max_concurrent bigint CHECK (max_concurrent > 0),
    ADD COLUMN max_queued bigint CHECK (max_queued >= 0),
    ADD COLUMN per_query_memory_bytes bigint CHECK (per_query_memory_bytes > 0),
    ADD COLUMN agent_memory_bytes bigint CHECK (agent_memory_bytes > 0),
    ADD COLUMN scan_budget_bytes bigint CHECK (scan_budget_bytes > 0),
    ADD COLUMN scan_budget_period text,
    ADD COLUMN max_scan_bytes bigint CHECK (max_scan_bytes > 0),
    ADD COLUMN max_query_seconds bigint CHECK (max_query_seconds > 0),
    ADD COLUMN max_result_rows bigint CHECK (max_result_rows > 0),
    ADD COLUMN max_result_bytes bigint CHECK (max_result_bytes > 0),
    ADD COLUMN tool_calls_per_minute bigint CHECK (tool_calls_per_minute > 0),
    ADD COLUMN max_calls_at_once bigint CHECK (max_calls_at_once > 0),
    ADD CONSTRAINT workspace_agent_settings_scan_budget
        CHECK ((scan_budget_bytes IS NULL) = (scan_budget_period IS NULL));

-- A change somebody proposed and a person decides on. The proposer, agent and deciding person have no key: the row is
-- read after they are gone.
CREATE TABLE proposals (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    id uuid NOT NULL,
    kind text NOT NULL,
    proposer_id uuid NOT NULL,
    proposer_name text NOT NULL,
    -- Where it was filed: `mcp` in this release.
    source text NOT NULL,
    summary text NOT NULL CHECK (char_length(summary) BETWEEN 1 AND 500),
    -- The API operation of an `api` proposal, the file's id of a `diff`.
    target text NOT NULL,
    -- The file version a `diff` was made against.
    base_version text,
    -- The object and the verb, derived from the target by the platform, never taken from the proposer.
    object_type text NOT NULL,
    object_id text NOT NULL,
    verb text NOT NULL,
    -- Ids, enum values, numbers and booleans stay here; a payload with free text is an object in the organization's
    -- storage, and the row keeps where it is, its hash and its size.
    payload jsonb,
    payload_object text,
    payload_sha256 bytea NOT NULL CHECK (octet_length(payload_sha256) = 32),
    payload_bytes bigint NOT NULL CHECK (payload_bytes BETWEEN 0 AND 1048576),
    state text NOT NULL DEFAULT 'open',
    created_at timestamptz NOT NULL DEFAULT now(),
    expires_at timestamptz NOT NULL,
    decided_by uuid,
    decided_at timestamptz,
    -- The applier's lease: every write of an outcome checks the epoch.
    lease_until timestamptz,
    lease_epoch bigint NOT NULL DEFAULT 0,
    applied_at timestamptz,
    error_class text,
    version bigint NOT NULL DEFAULT 1 CHECK (version > 0),
    PRIMARY KEY (org_id, workspace_id, id),
    FOREIGN KEY (org_id, workspace_id) REFERENCES workspaces (org_id, id),
    CHECK (payload IS NULL OR payload_object IS NULL),
    CHECK ((decided_by IS NULL) = (decided_at IS NULL))
);
-- The inbox, and the expiry pass.
CREATE INDEX proposals_open ON proposals (org_id, workspace_id, expires_at) WHERE state = 'open';
-- The same proposal filed again within ten minutes answers the open one.
CREATE INDEX proposals_repeat ON proposals (org_id, workspace_id, proposer_id, payload_sha256) WHERE state = 'open';
SELECT tenancy_apply('proposals', 'workspace');

-- Business context agents read beside a table's own comment: terms, relationships between tables, verified queries.
CREATE TABLE context_items (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    id uuid NOT NULL,
    -- `term`, `relationship` or `verified_query`.
    kind text NOT NULL,
    name text NOT NULL CHECK (char_length(name) BETWEEN 1 AND 200),
    name_key text NOT NULL,
    document jsonb NOT NULL CHECK (jsonb_typeof(document) = 'object'),
    -- The tables it is about: a reader who may not see one of them does not see the item.
    table_ids uuid[] NOT NULL DEFAULT '{}' CHECK (array_position(table_ids, NULL) IS NULL),
    -- `draft` or `published`; tools answer published items only.
    state text NOT NULL DEFAULT 'draft',
    created_by uuid NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    version bigint NOT NULL DEFAULT 1 CHECK (version > 0),
    PRIMARY KEY (org_id, workspace_id, id),
    FOREIGN KEY (org_id, workspace_id) REFERENCES workspaces (org_id, id)
);
CREATE UNIQUE INDEX context_items_name ON context_items (org_id, workspace_id, kind, name_key);
CREATE INDEX context_items_tables ON context_items USING gin (table_ids);
SELECT tenancy_apply('context_items', 'workspace');
