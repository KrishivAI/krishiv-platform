-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv authors
-- CM-T4 resize: a person's resize of a compute that should run leaves the cause `resize` on its claim row (stop,
-- then start; the pass drains the member of the old size and inserts one of the new size with this cause once it
-- ended). The other start paths keep a pending `resize`.
SET lock_timeout = '5s';

ALTER TABLE compute_claims DROP CONSTRAINT compute_claims_start_cause_check;
ALTER TABLE compute_claims ADD CONSTRAINT compute_claims_start_cause_check
    CHECK (start_cause IN ('restart', 'resize', 'scheduled', 'start', 'wake', 'statement'));
