-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
-- The alerts' evaluator (T12 DB1-c): what it remembers of an alert between two evaluations, and the statements it
-- starts.
SET lock_timeout = '5s';

-- The condition triggered and no evaluation has seen it end: an error or missing data leaves it as it is.
ALTER TABLE alert_states ADD COLUMN firing boolean NOT NULL DEFAULT false;

-- A statement that an alert's evaluation started, owned by the alert's run-as principal.
ALTER TABLE console_statements DROP CONSTRAINT console_statements_origin_check;
ALTER TABLE console_statements
    ADD CONSTRAINT console_statements_origin_check CHECK (origin IN ('console', 'mcp', 'alert'));
