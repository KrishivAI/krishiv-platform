-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv authors
-- The member's records collector reported a full buffer (reason word `records_buffer_full`).
SET lock_timeout = '5s';

ALTER TABLE compute_members ADD COLUMN records_buffer_full boolean NOT NULL DEFAULT false;
GRANT UPDATE (records_buffer_full) ON compute_members TO krishiv_platform_xorg;
