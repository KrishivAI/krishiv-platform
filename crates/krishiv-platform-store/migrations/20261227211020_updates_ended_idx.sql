-- no-transaction
-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
-- Finds the runs that are too old to keep.
--
-- Built CONCURRENTLY so runs go on being written during the build; that cannot run in a transaction, so this file is
-- `-- no-transaction` (sqlx's marker, which must be its first line) and holds this one statement. A build that fails
-- leaves an INVALID index of this name, and the rerun then refuses with "already exists" rather than accept it:
-- `DROP INDEX CONCURRENTLY updates_ended` and migrate again.
CREATE INDEX CONCURRENTLY updates_ended ON updates (ended_at) WHERE ended_at IS NOT NULL;
