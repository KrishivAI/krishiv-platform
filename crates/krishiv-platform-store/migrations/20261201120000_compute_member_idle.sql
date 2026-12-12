-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv authors
-- CM-T4 (CM-B): the idle stop (reading CS4).
--
-- `idle_since` is when a running member's idle window began: null while it is busy (a running or queued query,
-- or results still to fetch), before its first activity poll, and on a compute with no idle timeout. The reconcile
-- loop writes it with `last_seen_at` on each observation; a session opened later than it moves it forward (CS4: no
-- session created in the window). The loop stops the compute with `IdleStop` once `idle_since` plus the compute's
-- `idle_timeout` has passed; the API's `idle_stop_at` (section 10) is the same sum.
SET lock_timeout = '5s';

ALTER TABLE compute_members ADD COLUMN idle_since timestamptz;

GRANT UPDATE (idle_since) ON compute_members TO krishiv_platform_xorg;
