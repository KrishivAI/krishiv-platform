-- no-transaction
-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
-- The members whose object could not be deleted, which every sweep of the orphans reads.
--
-- Built CONCURRENTLY so writes to `compute_events` go on during the build; that cannot run in a transaction, so this
-- file is `-- no-transaction` (sqlx's marker, which must be its first line) and holds this one statement. A build that
-- fails leaves an INVALID index of this name, and the rerun then refuses with "already exists" rather than accept it:
-- `DROP INDEX CONCURRENTLY compute_events_orphaned` and migrate again.
CREATE INDEX CONCURRENTLY compute_events_orphaned ON compute_events (member_id, at)
    WHERE reason = 'MemberObjectOrphaned';
