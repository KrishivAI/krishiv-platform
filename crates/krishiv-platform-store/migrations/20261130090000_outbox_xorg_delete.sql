-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv authors
-- The outbox's named write for the cross-organization role (`api.md` section 3). The outbox is an organization table, so
-- the two-modes migration left that role `SELECT` only on it. Housekeeping's removal of aged rows (`OutboxRemoval`,
-- `store.outbox_aged`) deletes them one organization at a time, under that organization's settings, through the table's
-- `tenancy` policy; with no holder set the role still deletes nothing. The catalog check lists this line in
-- `XORG_GRANTS`.
SET lock_timeout = '5s';

GRANT DELETE ON outbox TO krishiv_platform_xorg;
