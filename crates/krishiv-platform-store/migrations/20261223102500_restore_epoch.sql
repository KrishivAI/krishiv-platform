-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
-- BKP-S: the times at which this database went back to an earlier point (`storage.md` section 6.5). Install-wide.
SET lock_timeout = '5s';

-- Written by the restore itself, as the owner role, before any service starts. While `released_at` is empty the
-- install is held: people sign in, read and query, and nothing deletes files or runs on a schedule.
CREATE TABLE restore_epoch (
    restored_at timestamptz PRIMARY KEY,
    -- The point the rows are from: when the backup's snapshot was taken.
    restored_to timestamptz NOT NULL,
    kind text NOT NULL CHECK (kind IN ('restored', 'promoted')),
    -- When the high-water mark was read, for an epoch found by its mark.
    mark_at timestamptz,
    -- Only a switch-over that proved it lost nothing writes true.
    lossless boolean NOT NULL DEFAULT false,
    -- False: the API tokens, agent credentials and MCP consents of the backup were ended.
    tokens_kept boolean NOT NULL DEFAULT false,
    -- When the rows were first compared with the files; the hold does not end before.
    checked_at timestamptz,
    -- The tables whose older version was accepted in this hold: a later check does not make them wait again.
    accepted uuid[] NOT NULL DEFAULT '{}',
    released_at timestamptz,
    CHECK (restored_to <= restored_at),
    CHECK (released_at >= restored_at),
    CHECK (NOT lossless OR kind = 'promoted')
);
-- One hold at a time: a restore made while held takes the older one's place.
CREATE UNIQUE INDEX restore_epoch_one_held ON restore_epoch ((true)) WHERE released_at IS NULL;
GRANT SELECT ON restore_epoch TO krishiv_platform_app, krishiv_platform_xorg;
