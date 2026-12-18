-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv authors
-- CT-T9 (CAT-A): the trash's purge (`krishiv_platform_catalog::trash`) reads the schemas and catalogs whose
-- `purge_after` has come, as `objects_purge` serves it for objects. The purge deletes as the cross-organization role
-- under each workspace's settings: `tenancy_apply` already granted that role `DELETE` on the catalog's workspace
-- tables. Before a folder purge it locks the object's row and checks it is still due (`SELECT ... FOR UPDATE`, so an
-- `UNDROP` on another node waits for the step's outcome); `FOR UPDATE` needs an `UPDATE` privilege, so the role gets
-- one on `updated_at`, a column it never writes (catalog section 10).
SET lock_timeout = '5s';

CREATE INDEX schemas_purge ON schemas (purge_after) WHERE deleted_at IS NOT NULL;
CREATE INDEX catalogs_purge ON catalogs (purge_after) WHERE deleted_at IS NOT NULL;

GRANT UPDATE (updated_at) ON objects TO krishiv_platform_xorg;
