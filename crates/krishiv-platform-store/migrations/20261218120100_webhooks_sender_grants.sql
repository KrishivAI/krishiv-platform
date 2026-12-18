-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
-- The webhook sender's writes as the cross-organization role (`api.md` section 8a): each
-- runs under one endpoint's workspace settings, through the table's `tenancy` policy, so with no holder set the role
-- still writes nothing. The catalog check lists these lines in `catalog/webhooks.rs`.
SET lock_timeout = '5s';

-- When the receiver last began to fail: the first failed attempt since the last `2xx`, where the retry window
-- starts. Per endpoint, not per event, so that a dead receiver becomes `failing` although the outbox drops its
-- events at the same 24 hours. Null while it is not `active`: resuming starts a new window.
ALTER TABLE webhook_endpoints ADD COLUMN failing_since timestamptz
    CHECK (state = 'active' OR failing_since IS NULL);

GRANT INSERT ON webhook_deliveries TO krishiv_platform_xorg;
GRANT UPDATE (position, state, state_reason, version, updated_at, failing_since) ON webhook_endpoints TO krishiv_platform_xorg;
