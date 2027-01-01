-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
-- Reads of a foreign catalog's tables. An engine asks for the address and the password of the database for each session
-- that it opens, and the row of that grant is a task of the connection that is claimed from the start: so it counts
-- against `read.max_sessions` beside the tests and the listings, and ends by its deadline when nobody tells its end.
-- `claimed_by` is `member:<id>`, which no instance of the data plane is called.
SET lock_timeout = '5s';

ALTER TABLE connection_tasks
    -- The member of a compute that reads, and its statement when the engine's token names one.
    ADD COLUMN member_id uuid,
    ADD COLUMN statement_id uuid,
    -- What is read, by its names in the database.
    ADD COLUMN schema_name text,
    ADD COLUMN table_name text,
    DROP CONSTRAINT connection_tasks_kind_check,
    ADD CONSTRAINT connection_tasks_kind_check CHECK (kind IN ('test', 'listing', 'read')) NOT VALID,
    DROP CONSTRAINT connection_tasks_listing,
    ADD CONSTRAINT connection_tasks_listing CHECK (
        (kind IN ('listing', 'read')) = (catalog_id IS NOT NULL) AND (kind = 'listing') = (generation IS NOT NULL)
    ) NOT VALID,
    DROP CONSTRAINT connection_tasks_failure,
    ADD CONSTRAINT connection_tasks_failure CHECK (
        failure IS NULL OR (kind IN ('listing', 'read') AND failure ~ '^[a-z_]{1,32}(:[0-9A-Z]{5})?$')
    ) NOT VALID,
    ADD CONSTRAINT connection_tasks_read CHECK (
        (kind = 'read') = (member_id IS NOT NULL)
        AND (kind = 'read') = (schema_name IS NOT NULL)
        AND (kind = 'read') = (table_name IS NOT NULL)
        AND (statement_id IS NULL OR kind = 'read')
        AND (kind <> 'read' OR state <> 'queued')
    ) NOT VALID;
