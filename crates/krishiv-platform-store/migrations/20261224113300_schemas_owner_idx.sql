-- no-transaction
-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
-- The live schemas of a catalog by owner. A list for a caller without a right over all of them reads the ids granted to them
-- and the rows they own; without this index the second half reads every row below the parent.
--
-- Built CONCURRENTLY so writes to `schemas` go on during the build; that cannot run in a transaction, so this file is
-- `-- no-transaction` (sqlx's marker, which must be its first line) and holds this one statement. A build that fails
-- leaves an INVALID index of this name, and the rerun then refuses with "already exists" rather than accept it:
-- `DROP INDEX CONCURRENTLY schemas_owner` and migrate again.
CREATE INDEX CONCURRENTLY schemas_owner
    ON schemas (org_id, workspace_id, catalog_id, owner_id)
    WHERE deleted_at IS NULL;
