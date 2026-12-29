-- no-transaction
-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
-- The marked statements whose audit record or history copy is still to be written; the record always comes first.
--
-- Built CONCURRENTLY so writes to `console_statements` go on during the build; that cannot run in a transaction, so
-- this file is `-- no-transaction` (sqlx's marker, which must be its first line) and holds this one statement. A build
-- that fails leaves an INVALID index of this name, and the rerun then refuses with "already exists" rather than accept
-- it: `DROP INDEX CONCURRENTLY console_statements_cancel_due` and migrate again.
CREATE INDEX CONCURRENTLY console_statements_cancel_due
    ON console_statements (finished_at)
    WHERE state = 'cancelled' AND cancel_marked_at IS NOT NULL AND cancel_copied_at IS NULL;
