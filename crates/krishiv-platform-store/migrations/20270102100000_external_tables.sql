-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
--
-- A catalog's server may tell what one table has only when it is asked for that table. Such a read is a task of its
-- own, of kind `table`. Which table it reads is not stored: no name of a customer's table is in this database. The
-- constraints are added NOT VALID, so no row is read under this file's lock; the next file validates them.
SET lock_timeout = '5s';

ALTER TABLE connection_tasks
    DROP CONSTRAINT connection_tasks_kind_check,
    ADD CONSTRAINT connection_tasks_kind_check CHECK (kind IN ('test', 'listing', 'table')) NOT VALID,
    DROP CONSTRAINT connection_tasks_listing,
    ADD CONSTRAINT connection_tasks_listing CHECK (
        (kind IN ('listing', 'table')) = (catalog_id IS NOT NULL)
        AND (kind IN ('listing', 'table')) = (generation IS NOT NULL)
    ) NOT VALID,
    DROP CONSTRAINT connection_tasks_failure,
    ADD CONSTRAINT connection_tasks_failure CHECK (
        failure IS NULL OR (kind IN ('listing', 'table') AND failure ~ '^[a-z_]{1,32}(:[0-9A-Z]{5})?$')
    ) NOT VALID;
