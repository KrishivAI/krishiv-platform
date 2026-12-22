-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv authors
-- A commit of the platform's own work (the branch housekeeping removes a ref): no principal made it, so the row names
-- the work, by the name rule of `queue_tasks`. Exactly one of the two is set.
SET lock_timeout = '5s';

ALTER TABLE commit_log ALTER COLUMN committed_by DROP NOT NULL;
ALTER TABLE commit_log ADD COLUMN committed_by_work text;
-- NOT VALID: `commit_log` is large and every commit writes it, so the scan runs in 20261218210003 under a lock that
-- lets commits go on. New rows are checked from here on.
ALTER TABLE commit_log ADD CONSTRAINT commit_log_work_name
    CHECK (committed_by_work ~ '^[a-z][a-z0-9_.]{0,62}$') NOT VALID;
ALTER TABLE commit_log ADD CONSTRAINT commit_log_one_committer
    CHECK ((committed_by IS NULL) <> (committed_by_work IS NULL)) NOT VALID;

-- The branch housekeeping, over every workspace: the discarded branches, the oldest first.
CREATE INDEX branches_discarding ON branches (discarded_at, id) WHERE state = 'discarding';
