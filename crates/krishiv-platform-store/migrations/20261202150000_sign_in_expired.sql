-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv authors
-- The sweep of ended sign-in rows (`sign_in_steps` and `passkey_ceremonies`): a step or a ceremony whose finish
-- never came stays past its `expires_at`, and `/auth/passkey:begin` without a step is public, so nothing else
-- would bound the table. Housekeeping's `ExpiredSignIns` (`store.sign_in_expired`) deletes them one organization
-- at a time, under that organization's settings, through each table's `tenancy` policy; with no holder set the
-- cross-organization role still deletes nothing. The catalog check lists both grants in `XORG_GRANTS`. The indexes
-- on `expires_at` keep the sweep's scan off the whole table.
SET lock_timeout = '5s';

GRANT DELETE ON sign_in_steps, passkey_ceremonies TO krishiv_platform_xorg;
CREATE INDEX sign_in_steps_expires ON sign_in_steps (expires_at);
CREATE INDEX passkey_ceremonies_expires ON passkey_ceremonies (expires_at);
