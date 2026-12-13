-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv authors
-- `design/platform-specs/computes.md` section 8.2 (T8 K2.1): the limits an admin has set since limits take effect.
-- 0.1 stored `limits` and sent none of them to a member, so a stored one must not begin to apply at the upgrade. A
-- limit is in force only where this column holds the same value as `limits`. The default makes every limit of a 0.1
-- row unconfirmed, and so is a value that a 0.1 process writes later (a rolling upgrade, a step back): it does not
-- know this column.
SET lock_timeout = '5s';

ALTER TABLE computes
    ADD COLUMN limits_confirmed jsonb NOT NULL DEFAULT '{}' CHECK (jsonb_typeof(limits_confirmed) = 'object');
