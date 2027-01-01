-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI

-- When a file was last written beside the logs of a run that had ended long before. The deletion of old logs passes
-- the run over for an hour after it: a write that was given up on can still reach the store. Null for most runs.
SET lock_timeout = '5s';

ALTER TABLE runs ADD COLUMN logs_late_at timestamptz;
