-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
-- Why the compute's last asked start got no start
-- slot, from the write that voids it until the next start is asked. A statement that waited on that start ends with
-- the queue's class.
SET lock_timeout = '5s';

ALTER TABLE compute_claims ADD COLUMN start_ended_as text CHECK (start_ended_as IN ('timeout', 'over_share'));
GRANT UPDATE (start_ended_as) ON compute_claims TO krishiv_platform_xorg;
