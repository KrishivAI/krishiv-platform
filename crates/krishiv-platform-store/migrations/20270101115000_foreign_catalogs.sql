-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
--
-- Foreign catalogs: a customer's database, shown under a catalog's name. Its schemas and tables are never stored
-- here; the data plane lists them, and the platform keeps a listing in memory under the catalog's `generation`.
SET lock_timeout = '5s';

ALTER TABLE catalogs
    -- One more for each refresh. A listing that was begun under an older one is never shown under a newer one.
    ADD COLUMN generation bigint NOT NULL DEFAULT 1,
    ADD COLUMN refreshed_at timestamptz;

-- A listing is a task of the data plane too. It names its catalog and the generation it lists. The constraints are
-- added NOT VALID, so no row is read under this file's lock; the next file validates them.
ALTER TABLE connection_tasks
    ADD COLUMN catalog_id uuid,
    ADD COLUMN generation bigint,
    -- Why a listing has no answer: one word of the platform's, and the SQLSTATE after a colon when there is one.
    ADD COLUMN failure text,
    DROP CONSTRAINT connection_tasks_kind_check,
    ADD CONSTRAINT connection_tasks_kind_check CHECK (kind IN ('test', 'listing')) NOT VALID,
    ADD CONSTRAINT connection_tasks_listing CHECK (
        (kind = 'listing') = (catalog_id IS NOT NULL) AND (kind = 'listing') = (generation IS NOT NULL)
    ) NOT VALID,
    ADD CONSTRAINT connection_tasks_failure CHECK (
        failure IS NULL OR (kind = 'listing' AND failure ~ '^[a-z_]{1,32}(:[0-9A-Z]{5})?$')
    ) NOT VALID;

-- One open listing of a catalog's generation: everybody who asks waits for the same one.
CREATE UNIQUE INDEX connection_tasks_one_listing ON connection_tasks (org_id, workspace_id, catalog_id, generation)
    WHERE kind = 'listing' AND state IN ('queued', 'claimed');
