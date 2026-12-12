-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv authors
-- The trash's purge (`krishiv_platform_catalog::trash`) locks a schema's or catalog's row before it deletes the
-- row's grants, as it does an object's (`SELECT ... FOR UPDATE SKIP LOCKED`). `FOR UPDATE` needs an `UPDATE`
-- privilege, so the cross-organization role gets one on `updated_at`, a column it never writes (catalog section 10).
SET lock_timeout = '5s';

GRANT UPDATE (updated_at) ON schemas, catalogs TO krishiv_platform_xorg;
