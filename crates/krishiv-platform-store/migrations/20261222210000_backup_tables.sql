-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
-- BKP-S: the schedule and the list of the install's backups. Both are install-wide: a backup holds the whole database.
SET lock_timeout = '5s';

-- One row, made here and off: a schedule is of use only once the backup worker is set up on the host. A backup is
-- due when `next_at` has passed; the worker moves it past now as it starts, so times missed while the install was
-- down give one backup and not one each.
CREATE TABLE backup_schedule (
    only_row boolean PRIMARY KEY DEFAULT true CHECK (only_row),
    enabled boolean NOT NULL DEFAULT false,
    cron text NOT NULL DEFAULT '0 2 * * *' CHECK (cron <> '' AND length(cron) <= 200),
    timezone text NOT NULL DEFAULT 'UTC' CHECK (timezone <> '' AND length(timezone) <= 100),
    keep integer NOT NULL DEFAULT 7 CHECK (keep BETWEEN 1 AND 90),
    -- The name of a target of the host's settings file; its address and credentials are never in the database.
    target text NOT NULL DEFAULT 'install' CHECK (target <> '' AND length(target) <= 100),
    next_at timestamptz,
    version bigint NOT NULL DEFAULT 1 CHECK (version >= 1),
    updated_at timestamptz NOT NULL DEFAULT now(),
    updated_by uuid,
    CHECK (enabled = (next_at IS NOT NULL))
);
INSERT INTO backup_schedule DEFAULT VALUES;
GRANT SELECT ON backup_schedule TO krishiv_platform_app, krishiv_platform_xorg;
GRANT UPDATE (enabled, cron, timezone, keep, target, next_at, version, updated_at, updated_by)
    ON backup_schedule TO krishiv_platform_app;
GRANT UPDATE (next_at) ON backup_schedule TO krishiv_platform_xorg;

CREATE TABLE backups (
    id uuid PRIMARY KEY,
    state text NOT NULL DEFAULT 'queued' CHECK (state IN ('queued', 'running', 'complete', 'failed')),
    trigger text NOT NULL DEFAULT 'manual' CHECK (trigger IN ('schedule', 'manual', 'upgrade')),
    target text NOT NULL CHECK (target <> '' AND length(target) <= 100),
    requested_at timestamptz NOT NULL DEFAULT now(),
    -- Who asked for a manual one. No foreign key: the row outlives the account.
    requested_by uuid,
    started_at timestamptz,
    finished_at timestamptz,
    size_bytes bigint CHECK (size_bytes >= 0),
    platform_version text,
    reason text CHECK (reason IN
        ('target_unreachable', 'target_refused', 'dump_failed', 'disk_full', 'interrupted', 'timeout')),
    verified_at timestamptz,
    CHECK ((trigger = 'manual') = (requested_by IS NOT NULL)),
    -- One that failed may never have started.
    CHECK (state = 'failed' OR (state = 'queued') = (started_at IS NULL)),
    CHECK ((state IN ('complete', 'failed')) = (finished_at IS NOT NULL)),
    CHECK ((state = 'failed') = (reason IS NOT NULL)),
    CHECK ((state = 'complete') = (size_bytes IS NOT NULL)),
    CHECK (state <> 'complete' OR platform_version IS NOT NULL),
    CHECK (verified_at IS NULL OR state = 'complete')
);
-- One at a time: a second request finds the first instead of waiting behind it.
CREATE UNIQUE INDEX backups_one_open ON backups ((true)) WHERE state IN ('queued', 'running');
-- The list, newest first.
CREATE INDEX backups_requested_idx ON backups (requested_at DESC, id DESC);
-- The application role gives neither the state nor the trigger, so all it can make is a queued manual request.
GRANT SELECT, INSERT (id, target, requested_by) ON backups TO krishiv_platform_app;
GRANT SELECT, INSERT, UPDATE, DELETE ON backups TO krishiv_platform_xorg;
