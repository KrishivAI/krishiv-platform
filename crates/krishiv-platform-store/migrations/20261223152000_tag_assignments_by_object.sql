-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
-- The tags on an object, found by its id: the delete that goes with a purged securable
-- (`krishiv_platform_access::purge`) knows no `object_type`, so an index with the type before the id made it read
-- every assignment of the workspace. The checker's read names both columns, and this index answers it as well.
--
-- `tag_assignments` came with the migrations just before this one, so the build is short and not CONCURRENTLY.
SET lock_timeout = '5s';

CREATE INDEX tag_assignments_by_object ON tag_assignments (org_id, workspace_id, object_id, object_type);
DROP INDEX tag_assignments_object;
