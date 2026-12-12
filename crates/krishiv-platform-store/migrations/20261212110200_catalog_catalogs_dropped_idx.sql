-- no-transaction
-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv authors
-- The order of "Recently deleted" over `catalogs`: newest drop first, then id, per workspace.
--
-- Built CONCURRENTLY so writes to `catalogs` go on during the build; that cannot run in a transaction, so this file is
-- `-- no-transaction` (sqlx's marker, which must be its first line) and holds this one statement. A build that fails
-- leaves an INVALID index of this name, and the rerun then refuses with "already exists" rather than accept it:
-- `DROP INDEX CONCURRENTLY catalogs_dropped` and migrate again.
CREATE INDEX CONCURRENTLY catalogs_dropped
    ON catalogs (org_id, workspace_id, deleted_at DESC, id)
    WHERE deleted_at IS NOT NULL;
