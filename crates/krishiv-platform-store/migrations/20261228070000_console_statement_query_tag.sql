-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI

-- A statement's `query_tag`, as its request named it: its history row's `tags` carry it, and usage and cost are
-- grouped by it. The column is empty on every row the table has, so adding it with its check rewrites nothing.
SET lock_timeout = '5s';

ALTER TABLE console_statements
    ADD COLUMN query_tag text
        CONSTRAINT console_statements_query_tag_check CHECK (char_length(query_tag) BETWEEN 1 AND 128);

-- The records writer copies the tag into the history row it writes at a query's end.
GRANT SELECT (query_tag) ON console_statements TO krishiv_platform_xorg;
