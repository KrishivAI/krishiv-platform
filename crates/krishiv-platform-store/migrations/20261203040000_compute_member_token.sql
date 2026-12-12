-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv authors
-- CM-T5: renewal of a member's compute-internal token.
--
-- `token_minted_at` is when the token the member's file holds was minted, written after the file by the reconcile
-- loop's renewal only: null until the first renewal, which the loop makes on the member's next pass after its start.
-- The token itself is never stored.
SET lock_timeout = '5s';

ALTER TABLE compute_members ADD COLUMN token_minted_at timestamptz;

GRANT UPDATE (token_minted_at) ON compute_members TO krishiv_platform_xorg;
