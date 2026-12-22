-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
--
-- records_usage_hours: who a member's running time went
-- to, hour by hour. The job `records.usage_split` writes both tables as the
-- application role, one member and hour a transaction, under the lock of the hour's row in `usage_hour_state`.
-- Ids are text as in `query_history`.

SET lock_timeout = '5s';

-- One row per member and hour. It goes 48 hours and 7 days after the hour's end; a missing row of an hour older
-- than that is read as final, and nothing makes one again.
CREATE TABLE usage_hour_state (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    compute_id text NOT NULL,
    member_id text NOT NULL,
    hour_start timestamptz NOT NULL CHECK (date_trunc('hour', hour_start, 'UTC') = hour_start),
    state text NOT NULL DEFAULT 'provisional' CHECK (state IN ('provisional', 'final')),
    -- Fixed at the hour's first split, so that a later change of a tag or of the owner never moves a past hour.
    cost_tags jsonb NOT NULL DEFAULT '{}'::jsonb CHECK (jsonb_typeof(cost_tags) = 'object'),
    owner_team_id uuid,
    declared_keys text[] NOT NULL,
    -- What the last split read. The same again means the same rows, so the hour is not written.
    input jsonb CHECK (jsonb_typeof(input) = 'object'),
    -- The hour's `not_attributed`, and what late records already took from it, for time that costs and time that does
    -- not.
    not_attributed_us bigint NOT NULL DEFAULT 0 CHECK (not_attributed_us >= 0),
    not_attributed_free_us bigint NOT NULL DEFAULT 0 CHECK (not_attributed_free_us >= 0),
    corrected_us bigint NOT NULL DEFAULT 0 CHECK (corrected_us >= 0),
    corrected_free_us bigint NOT NULL DEFAULT 0 CHECK (corrected_free_us >= 0),
    updated_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (org_id, workspace_id, compute_id, member_id, hour_start),
    FOREIGN KEY (org_id, workspace_id) REFERENCES workspaces (org_id, id),
    CHECK (state = 'provisional' OR input IS NOT NULL)
);
-- The job finds the hours that are not final across organizations; it reads no tag.
SELECT tenancy_apply('usage_hour_state', 'workspace', 'org_id',
                     ARRAY['org_id', 'workspace_id', 'compute_id', 'member_id', 'hour_start', 'state']);

-- One row per member, hour, party and flag `billable`. The rows of an hour without corrections add up to the member's
-- running time in it, to the microsecond; its corrections add up to zero.
CREATE TABLE usage_hours (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    id uuid NOT NULL DEFAULT gen_random_uuid(),
    hour_start timestamptz NOT NULL,
    compute_id text NOT NULL,
    compute_name text NOT NULL,
    member_id text NOT NULL,
    compute_size text NOT NULL,
    -- The size's cores on all its machines; null for a size that is in no list.
    size_cores integer CHECK (size_cores > 0),
    billable boolean NOT NULL,
    attribution text NOT NULL CHECK (attribution IN ('query', 'idle', 'not_attributed', 'late_correction')),
    session_id text,
    query_id text,
    principal_id text,
    principal_name text,
    principal_kind text,
    actor_id text,
    actor_name text,
    actor_kind text,
    job_id text,
    job_run_id text,
    cost_tags jsonb NOT NULL DEFAULT '{}'::jsonb CHECK (jsonb_typeof(cost_tags) = 'object'),
    owner_team_id uuid,
    quantity_us bigint NOT NULL,
    -- The part of `quantity_us` that was shared by wall time, since a query had no CPU figure.
    wall_us bigint NOT NULL DEFAULT 0 CHECK (wall_us >= 0),
    -- The final hour a correction corrects; null on every other row.
    corrects_hour_start timestamptz,
    -- A copy of `usage_hour_state.state`.
    state text NOT NULL DEFAULT 'provisional' CHECK (state IN ('provisional', 'final')),
    PRIMARY KEY (org_id, workspace_id, id),
    FOREIGN KEY (org_id, workspace_id) REFERENCES workspaces (org_id, id),
    CHECK ((query_id IS NULL) = (session_id IS NULL)),
    CHECK ((query_id IS NOT NULL) = (attribution IN ('query', 'late_correction'))),
    CHECK (attribution <> 'late_correction' OR corrects_hour_start IS NOT NULL),
    CHECK (corrects_hour_start IS NOT NULL OR quantity_us > 0)
);
CREATE INDEX usage_hours_member ON usage_hours (org_id, workspace_id, compute_id, member_id, hour_start);
CREATE INDEX usage_hours_hour ON usage_hours (org_id, workspace_id, hour_start);
-- Housekeeping deletes by the hour and reads no content.
SELECT tenancy_apply('usage_hours', 'workspace', 'org_id', ARRAY['org_id', 'workspace_id', 'id', 'hour_start']);
