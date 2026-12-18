-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv authors
-- CM-T3: `compute.local_users`, an operating-system user per `local` member.
--
-- `local_uid` (section 2) is the user of the range a member runs as. The reconcile loop takes the lowest free one
-- in a fenced transaction under one install-wide advisory lock, reading every organisation's rows with no holder
-- set. There is no unique index on `local_uid`: one without `org_id` is a cross-organization index, which
-- `tenancy.md` section 4 rule 5 allows only for its listed entries; the lock is what keeps two rows from holding
-- the same user. `local_uid` is never cleared: a user is free again once `local_uid_freed_at` is set
-- (20261206150100), after the member is final and its user's processes and directory are gone; the kept
-- `local_uid` names the compute whose member last held that user.
SET lock_timeout = '5s';

GRANT UPDATE (local_uid) ON compute_members TO krishiv_platform_xorg;
