-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv authors
-- The API frame's named writes for the cross-organization role (API1-1; `api.md` section 3; TN1-4's housekeeping
-- loop): housekeeping's `api.aged_rows` removes idempotency keys past 24 hours and finished operations past 7 days.
-- Both tables are organization tables, so the two-modes migration left that role `SELECT` only on them; the
-- removal deletes one organization at a time, under that organization's settings, through the table's `tenancy`
-- policy, as the outbox's removal does. (`operations` is a workspace table: the role has `DELETE` on it already.)
-- The catalog check lists both lines in `XORG_GRANTS`.
SET lock_timeout = '5s';

GRANT DELETE ON idempotency_keys TO krishiv_platform_xorg;
GRANT DELETE ON org_operations TO krishiv_platform_xorg;

-- The removal's hourly reads scan by age across every organization: small indexes keep them off the tables
-- (nit). Not unique, so the catalog check's tenancy-columns rule does not apply.
CREATE INDEX idempotency_keys_created_at ON idempotency_keys (created_at);
CREATE INDEX operations_finished_at ON operations (finished_at) WHERE finished_at IS NOT NULL;
CREATE INDEX org_operations_finished_at ON org_operations (finished_at) WHERE finished_at IS NOT NULL;
