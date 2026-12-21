-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
-- WR1-e: a table load is a row here too (`origin = 'load'`), so the housekeeping, the history, a cancel and the catalog's
-- check of an open row on the member cover it. `writes` is false for its preview and true for its append. The statement
-- routes read only `console` rows, so no person reaches a load's session, which may read by path.
SET lock_timeout = '5s';

ALTER TABLE console_statements
    DROP CONSTRAINT console_statements_origin_check,
    ADD CONSTRAINT console_statements_origin_check CHECK (origin IN ('console', 'mcp', 'load')),
    DROP CONSTRAINT console_statements_mcp_reads,
    ADD CONSTRAINT console_statements_mcp_reads CHECK (NOT writes OR origin <> 'mcp');
