-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
-- The compute of the hour a late correction corrects, which is not always the compute it lands on; null on every other
-- row, and on corrections written before this. A run's cost needs it to count a correction once (CG6-S).
SET lock_timeout = '5s';

ALTER TABLE usage_hours ADD COLUMN corrects_compute_id text;
