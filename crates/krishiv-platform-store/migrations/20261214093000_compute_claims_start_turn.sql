-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv authors
-- `design/platform-specs/computes.md` section 6.1 (T8 K2.2): the turn of the compute's entry in
-- `compute_start_queue`, while it may have one. A pass reads it with its snapshot, so that only the pass of a
-- compute that waits for a start slot, or holds one, takes the install's one admission row.
SET lock_timeout = '5s';

ALTER TABLE compute_claims ADD COLUMN start_turn bigint CHECK (start_turn >= 1);
GRANT UPDATE (start_turn) ON compute_claims TO krishiv_platform_xorg;
