-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
-- The alerts' evaluator (T12 DB1-c): what it remembers of an alert between two evaluations, and the statements it
-- starts.
SET lock_timeout = '5s';

-- The condition triggered and no evaluation has seen it end: an error or missing data leaves it as it is.
ALTER TABLE alert_states ADD COLUMN firing boolean NOT NULL DEFAULT false;
-- For the alert evaluator's count of the alerts that fire (T12 DB1-c), taken at every pass over the whole install: the
-- cross-organization role reads this one yes or no besides which alerts are due or running, and still no state,
-- number, document or statement.
CREATE INDEX alert_states_firing ON alert_states (alert_id) WHERE firing;
GRANT SELECT (firing) ON alert_states TO krishiv_platform_xorg;

-- A statement that an alert's evaluation started, owned by the alert's run-as principal. It only reads. The constraints
-- are added NOT VALID, so no row is read under this file's lock; the next file validates them.
ALTER TABLE console_statements
    DROP CONSTRAINT console_statements_origin_check,
    ADD CONSTRAINT console_statements_origin_check
        CHECK (origin IN ('console', 'mcp', 'load', 'lineage', 'check', 'alert')) NOT VALID,
    DROP CONSTRAINT console_statements_mcp_reads,
    ADD CONSTRAINT console_statements_mcp_reads
        CHECK (NOT writes OR origin NOT IN ('mcp', 'lineage', 'check', 'alert')) NOT VALID;
