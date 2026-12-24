-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv authors
-- Repair of a run (the jobs specification, section 10). A repair with the job's current version runs as the principal the
-- job runs as now; a later repair with the run's original version needs the one the run started with.
SET lock_timeout = '5s';

ALTER TABLE runs ADD COLUMN first_run_as uuid;
COMMENT ON COLUMN runs.first_run_as IS
    'Whom the run ran as before its first repair; null for a run never repaired (run_as_principal has it).';
