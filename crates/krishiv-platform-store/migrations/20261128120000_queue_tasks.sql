-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv authors
-- The queue module's lease table (TN1-4): one row per piece of work that a loop runs on a timer (housekeeping
-- first). A claim takes the row with `FOR UPDATE SKIP LOCKED`, sets its holder and raises its epoch; every
-- write of the work is fenced by that pair. Install-wide: the loops cross organizations and run as the
-- cross-organization role. Not the relay's lease (`relay_lease`, a table of its own, so the position role's
-- grant never reaches these rows).
SET lock_timeout = '5s';

CREATE TABLE queue_tasks (
    name text PRIMARY KEY CHECK (name ~ '^[a-z][a-z0-9_.]{0,62}$'),
    period_us bigint NOT NULL CHECK (period_us > 0),
    due_at timestamptz NOT NULL,
    holder uuid,
    epoch bigint NOT NULL DEFAULT 0,
    lease_expires_at timestamptz,
    finished_at timestamptz,
    CHECK ((holder IS NULL) = (lease_expires_at IS NULL))
);
GRANT SELECT, INSERT, UPDATE ON queue_tasks TO krishiv_platform_xorg;
