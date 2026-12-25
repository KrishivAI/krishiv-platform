-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
-- Auto's loop, idle half (T8 RT2-a1, K2.4 second slice): where its evidence starts, and the record of what it changed.
--
-- `auto_since`: the loop counts a compute's idle stops only after the later of this and its last idle decision. A
-- `PATCH` that names `idle_timeout`, `auto`, `mode` or `pinned` sets it to `now()` in the same `UPDATE`, a create to the
-- create's time (the default). Starts, stops and resizes leave it, which is why `updated_at` cannot serve. A compute that
-- exists counts its evidence from this migration, not from the last 7 days.
SET lock_timeout = '5s';

ALTER TABLE computes ADD COLUMN auto_since timestamptz NOT NULL DEFAULT now();

-- One row per change Auto made to a knob; a held change writes none. `signals` holds aggregates only (counts and
-- seconds), never a query, a statement or a principal. The housekeeping removes rows past 30 days.
CREATE TABLE compute_auto_decisions (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    id uuid NOT NULL,
    compute_id uuid NOT NULL,
    decided_at timestamptz NOT NULL,
    knob text NOT NULL CHECK (knob IN ('idle_timeout', 'concurrency')),
    from_value bigint NOT NULL,
    to_value bigint NOT NULL,
    reason text NOT NULL CHECK (reason IN ('queue_wait', 'spill', 'oom', 'idle_unused', 'idle_returned', 'install_max')),
    signals jsonb NOT NULL DEFAULT '{}' CHECK (jsonb_typeof(signals) = 'object'),
    PRIMARY KEY (org_id, workspace_id, id),
    FOREIGN KEY (org_id, workspace_id, compute_id) REFERENCES computes (org_id, workspace_id, id) ON DELETE CASCADE
);
-- The route (newest first, by compute) and the loop's last change of a knob.
CREATE INDEX compute_auto_decisions_newest
    ON compute_auto_decisions (org_id, workspace_id, compute_id, decided_at DESC, id DESC);
-- The housekeeping's removal by age.
CREATE INDEX compute_auto_decisions_aged ON compute_auto_decisions (decided_at);
-- The loop and the route write and read as the workspace's application role, under the claim row lock; the
-- cross-organization role finds the aged rows and deletes them under each holder (its default `DELETE`).
SELECT tenancy_apply('compute_auto_decisions', 'workspace');
