-- no-transaction
-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv authors
-- CM-T3: the last holder of each free `compute.local_users` user (20261206150100), read under the allocation lock
-- only while a member waits for a user.
--
-- Built CONCURRENTLY so member writes go on during the build; that cannot run in a transaction, so this file is
-- `-- no-transaction` (sqlx's marker, which must be its first line) and holds this one statement. A build that
-- fails leaves an INVALID index of this name, and the rerun then refuses with "already exists" rather than accept
-- it: `DROP INDEX CONCURRENTLY compute_members_local_uid_last_holder_idx` and migrate again.
CREATE INDEX CONCURRENTLY compute_members_local_uid_last_holder_idx
    ON compute_members (local_uid, local_uid_freed_at DESC)
    WHERE local_uid_freed_at IS NOT NULL;
