-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
-- The `job_finished` trigger: a run of one job ends and starts a run of another.
SET lock_timeout = '5s';

-- `upstream_job_id` is the job whose runs a `job_finished` trigger follows, resolved from the definition when it is
-- saved, so a rename does not break it. No foreign key: deleting that job leaves the trigger, which then never fires.
-- `feed_position` is the outbox position an event trigger has read to; null while the job is paused.
-- `feed_read_at` is when it was set: a run that ended later, and whose event is no longer there, was missed.
ALTER TABLE job_triggers ADD COLUMN upstream_job_id uuid, ADD COLUMN feed_position bigint,
    ADD COLUMN feed_read_at timestamptz NOT NULL DEFAULT now();
-- A volatile default on the added column would rewrite the table; set afterwards, it is only for new rows.
ALTER TABLE job_triggers ALTER COLUMN feed_read_at SET DEFAULT clock_timestamp();
-- Not CONCURRENTLY: no row has a position yet, so the index is empty, and `job_triggers` is small.
CREATE INDEX job_triggers_feed ON job_triggers (id) WHERE enabled AND feed_position IS NOT NULL;

-- The events a run was started by or joined by: ids only.
ALTER TABLE runs ADD COLUMN trigger_ref jsonb;

-- The Trigger loop: an event trigger's consumption, and an event that joins a queued run.
GRANT UPDATE (feed_position, feed_read_at) ON job_triggers TO krishiv_platform_xorg;
GRANT UPDATE (trigger_ref) ON runs TO krishiv_platform_xorg;
