-- no-transaction
-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
-- The live schemas of a catalog by the bytes of their names: what every page of a list reads, so a page costs its own
-- rows and not a sort of them all. `schemas_live_name` cannot serve it: its names are in the database's collation.
--
-- Built CONCURRENTLY so writes to `schemas` go on during the build; that cannot run in a transaction, so this file
-- is `-- no-transaction` (sqlx's marker, which must be its first line) and holds this one statement. A build that
-- fails leaves an INVALID index of this name, and the rerun then refuses with "already exists" rather than accept it:
-- `DROP INDEX CONCURRENTLY schemas_list` and migrate again.
CREATE INDEX CONCURRENTLY schemas_list
    ON schemas (org_id, workspace_id, catalog_id, name_key COLLATE "C", id)
    WHERE deleted_at IS NULL;
