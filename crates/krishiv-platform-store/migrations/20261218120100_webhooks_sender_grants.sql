-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
-- The webhook sender's writes as the cross-organization role (`api.md` section 8a): each
-- runs under one endpoint's workspace settings, through the table's `tenancy` policy, so with no holder set the role
-- still writes nothing. The catalog check lists these lines in `XORG_GRANTS`.
SET lock_timeout = '5s';

GRANT INSERT ON webhook_deliveries TO krishiv_platform_xorg;
GRANT UPDATE (position, state, state_reason, version, updated_at) ON webhook_endpoints TO krishiv_platform_xorg;
