-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv authors
-- CM-T3: when a member's `compute.local_users` user is free again.
--
-- `local_uid` is kept once written: it records which user the member ran as, and names the compute whose member
-- last held a user (a freed user goes back to a waiting member of that compute first). A user is held while a row
-- names it in `local_uid` with `local_uid_freed_at` NULL. The reconcile loop sets `local_uid_freed_at` once the
-- member is final and its object is deleted (on `local`: its user's processes and its directory are gone), or at
-- once when it never had an object. `local_uid_held_back` marks a user whose member's object did not delete within
-- the bound (the orphan): it stays held until `krishiv doctor` or the orphan sweep (section 6.7) frees it.
--
-- The database does not refuse removing a compute whose member still holds a user, as it does not for a live
-- member (20261130160000): the cascade would drop the only row naming the user and the next allocation would hand
-- it out while its processes may still run. No code removes a compute yet: the slice that adds the housekeeping
-- delete or the workspace purge must refuse a compute with a row where
-- `local_uid IS NOT NULL AND local_uid_freed_at IS NULL` (computes.md section 6.8).
-- The two checks are added NOT VALID, so this lock is held only for the catalog change: existing rows have the new
-- columns' defaults and are validated by 20261206150200 under a lock that lets reads and writes go on. New writes
-- are checked from here on. The last-holder index is built CONCURRENTLY by 20261206150300.
SET lock_timeout = '5s';

ALTER TABLE compute_members
    ADD COLUMN local_uid_freed_at timestamptz,
    ADD COLUMN local_uid_held_back boolean NOT NULL DEFAULT false,
    ADD CONSTRAINT compute_members_local_uid_freed_check
        CHECK (local_uid_freed_at IS NULL OR local_uid IS NOT NULL) NOT VALID,
    ADD CONSTRAINT compute_members_local_uid_held_back_check
        CHECK (NOT local_uid_held_back OR (local_uid IS NOT NULL AND local_uid_freed_at IS NULL)) NOT VALID;

GRANT UPDATE (local_uid_freed_at, local_uid_held_back) ON compute_members TO krishiv_platform_xorg;
