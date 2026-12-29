-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
SET lock_timeout = '5s';

-- What a trigger of kind job_finished, table_updated or file_arrived watches, and how far it has read the events.
ALTER TABLE pipeline_triggers
    ADD COLUMN upstream_job_id uuid,
    ADD COLUMN watched_tables uuid[],
    ADD COLUMN volume_ref text,
    ADD COLUMN volume_prefix text,
    ADD COLUMN feed_position bigint,
    -- An event has come that no run was started for yet.
    ADD COLUMN feed_due boolean NOT NULL DEFAULT false,
    -- The watched tables updated since the trigger last started a run.
    ADD COLUMN feed_seen uuid[] NOT NULL DEFAULT '{}',
    ADD COLUMN feed_lost boolean NOT NULL DEFAULT false,
    ADD COLUMN last_fired_at timestamptz;
