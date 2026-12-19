-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
-- WR1-a: whether the statement's engine session may write. Written once, with the member, before the submit; every
-- later call of the statement (a page, a cancel, the housekeeping's reattach) names the same session, so it reads this.
-- A statement of the MCP route only reads, whatever asks for it: the table refuses another.
SET lock_timeout = '5s';

ALTER TABLE console_statements
    ADD COLUMN writes boolean NOT NULL DEFAULT false
        CONSTRAINT console_statements_mcp_reads CHECK (NOT writes OR origin = 'console');
-- The housekeeping loop reattaches by it.
GRANT SELECT (writes) ON console_statements TO krishiv_platform_xorg;
