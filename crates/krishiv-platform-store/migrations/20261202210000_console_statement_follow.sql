-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv authors
-- HQ1-1 slice 3: the housekeeping loop asks the engine about a statement's operation
-- ("The operation is kept").
--
-- The engine keys a session by its user, so the loop's role reads whose statement it is (`owner_principal`);
-- `updated_at` is when a running or succeeded row was last asked about (its next turn follows, whatever the answer).
-- The loop still never reads the key, the request's hash, the `jti`, the cursor or the error.
SET lock_timeout = '5s';

GRANT SELECT (owner_principal, updated_at) ON console_statements TO krishiv_platform_xorg;

-- The rows due to be asked, oldest first: running ones, and results inside their hour.
CREATE INDEX console_statements_follow ON console_statements (updated_at) WHERE state IN ('running', 'succeeded');
