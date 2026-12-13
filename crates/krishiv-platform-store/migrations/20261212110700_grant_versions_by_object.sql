-- no-transaction
-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv authors
-- The rows of `grant_versions` on one securable and on the paths under it (`<id>/...`), whatever their `object_type`: the
-- delete that goes with a purged securable (`krishiv_platform_access::purge`). In byte order (`COLLATE "C"`), so the
-- paths under an id are one range.
--
-- Built CONCURRENTLY so writes to `grant_versions` go on during the build; that cannot run in a transaction, so this file is
-- `-- no-transaction` (sqlx's marker, which must be its first line) and holds this one statement. A build that fails
-- leaves an INVALID index of this name, and the rerun then refuses with "already exists" rather than accept it:
-- `DROP INDEX CONCURRENTLY grant_versions_by_object` and migrate again.
CREATE INDEX CONCURRENTLY grant_versions_by_object
    ON grant_versions (org_id, workspace_id, object_id COLLATE "C");
