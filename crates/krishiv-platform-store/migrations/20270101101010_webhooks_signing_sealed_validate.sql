-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
-- Validates the checks of a webhook's sealed signing secrets (20270101101000).
SET lock_timeout = '5s';

ALTER TABLE webhook_endpoints VALIDATE CONSTRAINT webhook_endpoints_signing_check;
ALTER TABLE webhook_endpoints VALIDATE CONSTRAINT webhook_endpoints_previous_check;
