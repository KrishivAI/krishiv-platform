-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
--
-- compute_reports: how a registered compute delivers its own records: its tokens, the position of each of its event
-- rings, and the counters of its limits. A compute's delete is an update of its row, so the delete removes these rows
-- itself, in its transaction; the cascade is for the workspace's purge.

SET lock_timeout = '5s';

-- The token is shown once; its SHA-256 is all that is kept (256 random bits need no slow hash).
CREATE TABLE compute_report_tokens (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    compute_id uuid NOT NULL,
    id uuid NOT NULL,
    token_hash bytea NOT NULL CHECK (octet_length(token_hash) = 32),
    -- The principal that made it; no foreign key, so a removed person's token still says who.
    created_by uuid NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    last_used_at timestamptz,
    expires_at timestamptz,
    revoked_at timestamptz,
    CHECK (expires_at > created_at),
    PRIMARY KEY (org_id, workspace_id, id),
    FOREIGN KEY (org_id, workspace_id, compute_id) REFERENCES computes (org_id, workspace_id, id) ON DELETE CASCADE
);
-- The lookup has only the hash: the request has no organization until its token is found.
CREATE UNIQUE INDEX compute_report_tokens_hash ON compute_report_tokens (token_hash);
CREATE INDEX compute_report_tokens_compute ON compute_report_tokens (org_id, workspace_id, compute_id);
-- The delivery reads whether its token is still live and marks the use; it never reads a hash.
SELECT tenancy_apply('compute_report_tokens', 'workspace', 'org_id',
                     ARRAY['org_id', 'workspace_id', 'compute_id', 'id', 'last_used_at', 'expires_at', 'revoked_at']);
GRANT UPDATE (last_used_at) ON compute_report_tokens TO krishiv_platform_xorg;
-- compute_report_token_find() runs as the owner, under forced row security.
CREATE POLICY owner_read ON compute_report_tokens FOR SELECT TO krishiv_platform_owner USING (true);

-- Whose token has this SHA-256. No row for an unknown, revoked or expired one, or one of a compute that is deleted or
-- not a registered one, so the caller cannot tell these apart.
CREATE FUNCTION compute_report_token_find(hash bytea)
RETURNS TABLE (org_id uuid, workspace_id uuid, compute_id uuid, token_id uuid)
LANGUAGE sql
SECURITY DEFINER
SET search_path = pg_catalog, public, pg_temp
AS $fn$
    SELECT t.org_id, t.workspace_id, t.compute_id, t.id
    FROM compute_report_tokens t
    JOIN computes c ON c.org_id = t.org_id AND c.workspace_id = t.workspace_id AND c.id = t.compute_id
    WHERE t.token_hash = hash AND t.revoked_at IS NULL
      AND (t.expires_at IS NULL OR t.expires_at > clock_timestamp())
      AND c.deleted_at IS NULL AND c.backend = 'registered'
$fn$;
REVOKE EXECUTE ON FUNCTION compute_report_token_find(bytea) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION compute_report_token_find(bytea) TO krishiv_platform_app;

-- How far each event ring of a compute was read. `position` is the sender's `segment:offset`; a jump past it is a gap
-- the compute's page shows.
CREATE TABLE compute_report_positions (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    compute_id uuid NOT NULL,
    ring text NOT NULL CHECK (length(ring) BETWEEN 1 AND 64),
    segment bigint NOT NULL CHECK (segment >= 0),
    byte_offset bigint NOT NULL CHECK (byte_offset >= 0),
    gaps bigint NOT NULL DEFAULT 0 CHECK (gaps >= 0),
    -- Known only for a jump inside one segment.
    lost_bytes bigint NOT NULL DEFAULT 0 CHECK (lost_bytes >= 0),
    created_at timestamptz NOT NULL DEFAULT now(),
    last_used_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (org_id, workspace_id, compute_id, ring),
    FOREIGN KEY (org_id, workspace_id, compute_id) REFERENCES computes (org_id, workspace_id, id) ON DELETE CASCADE
);
SELECT tenancy_apply('compute_report_positions', 'workspace', xorg_writes => ARRAY['INSERT', 'UPDATE', 'DELETE']);

-- The counters of a compute's limits. A batch holds this row's lock, so two at once cannot pass a limit together.
-- `rings_new` stands here so that a removed ring does not free its place in the hour.
CREATE TABLE compute_report_state (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    compute_id uuid NOT NULL,
    -- The UTC day of `rows_today` and `not_taken`.
    day date NOT NULL,
    rows_today bigint NOT NULL DEFAULT 0 CHECK (rows_today >= 0),
    not_taken bigint NOT NULL DEFAULT 0 CHECK (not_taken >= 0),
    hour_started_at timestamptz NOT NULL,
    rings_new integer NOT NULL DEFAULT 0 CHECK (rings_new >= 0),
    last_report_at timestamptz,
    PRIMARY KEY (org_id, workspace_id, compute_id),
    FOREIGN KEY (org_id, workspace_id, compute_id) REFERENCES computes (org_id, workspace_id, id) ON DELETE CASCADE
);
SELECT tenancy_apply('compute_report_state', 'workspace', xorg_writes => ARRAY['INSERT', 'UPDATE', 'DELETE']);
