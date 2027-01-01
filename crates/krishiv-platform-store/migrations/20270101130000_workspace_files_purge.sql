-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
-- The purge of a deleted workspace (`krishiv_platform_tenancy::purge`) ends the time in the trash of the workspace's
-- objects with files, so that the trash's purge deletes them. It writes as the cross-organization role under the
-- workspace's settings, and only these three columns.
SET lock_timeout = '5s';

GRANT UPDATE (deleted_at, purge_after, purge_requested_at) ON objects TO krishiv_platform_xorg;
