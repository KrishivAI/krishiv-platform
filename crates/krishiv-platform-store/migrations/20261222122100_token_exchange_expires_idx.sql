-- no-transaction
-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
-- The ended API tokens housekeeping's sweep deletes (`store.sign_in_expired`); a token without end is never swept.
--
-- Built CONCURRENTLY so writes to `api_tokens` go on during the build; that cannot run in a transaction, so this file
-- is `-- no-transaction` (sqlx's marker, which must be its first line) and holds this one statement. A build that
-- fails leaves an INVALID index of this name, and the rerun then refuses with "already exists" rather than accept it:
-- `DROP INDEX CONCURRENTLY api_tokens_expires` and migrate again.
CREATE INDEX CONCURRENTLY api_tokens_expires
    ON api_tokens (expires_at)
    WHERE expires_at IS NOT NULL;
