-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
-- The purge of a deleted workspace (`krishiv_platform_tenancy::purge`) ends the time in the trash of the workspace's
-- objects with files, so that the trash's purge deletes them. It writes as the cross-organization role under the
-- workspace's settings, and only the columns below.
SET lock_timeout = '5s';

GRANT UPDATE (deleted_at, purge_after, purge_requested_at) ON objects TO krishiv_platform_xorg;

-- The trigger `objects_table_quality_trashed` runs with that write: a table in the trash has no load to wait for, and
-- its open quality events end.
GRANT UPDATE (late_after_at, load_closes_at) ON table_quality_state TO krishiv_platform_xorg;
GRANT SELECT (fired_at), UPDATE (resolved_at) ON alert_events TO krishiv_platform_xorg;
