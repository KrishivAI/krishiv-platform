-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI

-- When a run's stored logs were deleted because they passed the log retention
-- (`[jobs] log_retention_days`). Null while the run may still have logs. A
-- repaired run writes logs again, so the repair sets it back to null.
SET lock_timeout = '5s';

ALTER TABLE runs ADD COLUMN logs_removed_at timestamptz;

-- The hourly retention pass reads ended runs whose logs are still there,
-- oldest first.
CREATE INDEX runs_logs_to_remove ON runs (ended_at, id)
    WHERE logs_removed_at IS NULL AND ended_at IS NOT NULL;
