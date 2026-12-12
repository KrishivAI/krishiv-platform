-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv authors
-- HQ1-1: the temporary statement routes' metadata row ("Statements, temporary"; removed with those routes
-- when a statement API branch lands).
--
-- A row holds a statement's metadata, never its data: no text of a result, no rows, no cache. `platformd` chooses
-- the engine session id and the operation id, commits the row `pending` with them and the `Idempotency-Key`, and
-- only then submits, so any replica serves any later call of the statement from the row: the stored member (never
-- the compute's endpoint), the stored cursor. A repeat submits again with the same ids only within the resubmit
-- window (5 min from `created_at`); past it the housekeeping loop (every 60 s, the cross-organization role)
-- reattaches a `pending` row or ends it `KRISHIV_STATEMENT_OUTCOME_UNKNOWN`, and removes rows at `expires_at`
-- (the helper's `DELETE` on a workspace table). The loop's other writes are the column grants below, each an
-- entry of the testkit's `XORG_GRANTS`.
SET lock_timeout = '5s';

CREATE TABLE console_statements (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    id uuid NOT NULL,
    -- The person the statement is theirs: only they read it (anyone else 404), and the key's scope.
    owner_principal uuid NOT NULL,
    -- `console` (the SQL editor's routes) or `mcp` (the platform MCP's route, with the token's `jti`; section 10
    -- "The platform MCP's statement route").
    origin text NOT NULL CHECK (origin IN ('console', 'mcp')),
    jti text CHECK (jti <> '' AND length(jti) <= 255),
    compute_id uuid NOT NULL,
    -- The member the statement is submitted to, written by the route before the submit (so a `pending` row with
    -- none was never submitted); NULL while the compute starts (`pending`, section 6.2). Not a
    -- foreign key: the row outlives a removed member, whose loss is the `KRISHIV_STATEMENT_MEMBER_LOST` rule.
    member_id uuid,
    session_id uuid NOT NULL,
    operation_id uuid NOT NULL,
    -- The engine's handle of the operation, from the submit's answer.
    engine_handle text CHECK (length(engine_handle) <= 1024),
    -- The next page's position in the engine's result.
    page_cursor text CHECK (length(page_cursor) <= 4096),
    idempotency_key text NOT NULL CHECK (idempotency_key <> '' AND length(idempotency_key) <= 255),
    -- SHA-256 of the request as the route canonicalises it: the same key with another hash is a 422 `idempotency_mismatch`.
    request_hash bytea NOT NULL CHECK (length(request_hash) = 32),
    state text NOT NULL DEFAULT 'pending'
        CHECK (state IN ('pending', 'running', 'succeeded', 'failed', 'cancelled', 'not_started')),
    -- A `failed` statement's class (the engine's, or `KRISHIV_STATEMENT_*`) and its error object: SQLSTATE and
    -- position, or one of the platform's fixed messages; never the engine's message, which can quote a value
    -- (section 10 rule (2)).
    error_class text CHECK (length(error_class) <= 255),
    error jsonb CHECK (octet_length(error::text) <= 16384),
    created_at timestamptz NOT NULL DEFAULT now(),
    submitted_at timestamptz,
    finished_at timestamptz,
    -- Removal by the housekeeping loop; a page read moves it (the result's 1 h life).
    expires_at timestamptz NOT NULL,
    updated_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (org_id, workspace_id, id),
    FOREIGN KEY (org_id, workspace_id, compute_id) REFERENCES computes (org_id, workspace_id, id) ON DELETE CASCADE,
    CHECK ((origin = 'mcp') = (jti IS NOT NULL)),
    CHECK ((state = 'failed') = (error_class IS NOT NULL)),
    CHECK (error IS NULL OR error_class IS NOT NULL),
    CHECK ((state IN ('succeeded', 'failed', 'cancelled', 'not_started')) = (finished_at IS NOT NULL)),
    CHECK (state <> 'not_started' OR origin = 'mcp'),
    CHECK (state <> 'running' OR (member_id IS NOT NULL AND submitted_at IS NOT NULL))
);
-- An `Idempotency-Key` is scoped to the owner principal and the workspace (and for the MCP route to the `jti`).
CREATE UNIQUE INDEX console_statements_key
    ON console_statements (org_id, workspace_id, owner_principal, origin, coalesce(jti, ''), idempotency_key);
-- The housekeeping loop: `pending` rows past the window, and rows past `expires_at`.
CREATE INDEX console_statements_pending ON console_statements (created_at) WHERE state = 'pending';
CREATE INDEX console_statements_expiry ON console_statements (expires_at);
-- The housekeeping role reads only what its statements name: the ids a reattach looks an operation up by, the
-- state and the times (never the key, the request's hash, the `jti` or the error).
SELECT tenancy_apply('console_statements', 'workspace', 'org_id',
                     ARRAY['org_id', 'workspace_id', 'id', 'origin', 'compute_id', 'member_id', 'session_id',
                           'operation_id', 'engine_handle', 'state', 'created_at', 'submitted_at', 'finished_at',
                           'expires_at']);

-- The housekeeping loop (section 10): a `pending` row past the resubmit window it follows by reattaching (`running`
-- on the member that has it: `member_id`, `submitted_at`), or ends `failed` `KRISHIV_STATEMENT_OUTCOME_UNKNOWN`; a
-- running statement whose member is gone ends `failed` `KRISHIV_STATEMENT_MEMBER_LOST`; an end moves `expires_at`.
GRANT UPDATE (state, member_id, engine_handle, error_class, error, submitted_at, finished_at, expires_at, updated_at)
    ON console_statements TO krishiv_platform_xorg;
