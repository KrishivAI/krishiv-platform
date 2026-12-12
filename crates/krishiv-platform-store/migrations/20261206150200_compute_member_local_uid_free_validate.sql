-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv authors
-- CM-T3: validates the two `compute.local_users` checks 20261206150100 added NOT VALID. VALIDATE CONSTRAINT takes a
-- SHARE UPDATE EXCLUSIVE lock, so the scan of `compute_members` runs while the previous version reads and writes.
SET lock_timeout = '5s';

ALTER TABLE compute_members VALIDATE CONSTRAINT compute_members_local_uid_freed_check;
ALTER TABLE compute_members VALIDATE CONSTRAINT compute_members_local_uid_held_back_check;
