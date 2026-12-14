-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv authors
-- `design/platform-specs/computes.md` sections 6.1 and 6.5 (T8 K2.2): why the member starts whose start waits for a
-- slot. A pass decides it from the members that ended in the last 10 minutes; a start may wait longer, and it keeps
-- the cause it was queued with (a crash restart is neither billed nor counted as a person's start).
SET lock_timeout = '5s';

ALTER TABLE compute_claims ADD COLUMN queued_cause text;
GRANT UPDATE (queued_cause) ON compute_claims TO krishiv_platform_xorg;
