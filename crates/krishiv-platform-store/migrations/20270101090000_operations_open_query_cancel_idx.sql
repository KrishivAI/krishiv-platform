-- no-transaction
-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
-- The cancels of a query that have not ended, which the housekeeping work `computes.query_cancels` reads each minute.
--
-- Built CONCURRENTLY so writes to `operations` go on during the build; that cannot run in a transaction, so this file
-- is `-- no-transaction` (sqlx's marker, which must be its first line) and holds this one statement. A build that fails
-- leaves an INVALID index of this name, and the rerun then refuses with "already exists" rather than accept it:
-- `DROP INDEX CONCURRENTLY operations_open_query_cancel` and migrate again.
CREATE INDEX CONCURRENTLY operations_open_query_cancel ON operations (created_at)
    WHERE kind = 'compute.query_cancel' AND state = 'running';
