-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
-- table_refreshes.reasons: every reason the engine gave for how it refreshed a dataset, the main one first. `reason`
-- stays the first of them, for a server of the version before.
SET lock_timeout = '5s';

ALTER TABLE table_refreshes ADD COLUMN reasons text[] NOT NULL DEFAULT '{}';
