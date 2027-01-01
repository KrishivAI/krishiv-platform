-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
-- A dataset that an AUTO CDC flow fills has a second table, in which the engine keeps what it needs for the next run:
-- the keys that were deleted, or the changes that came out of order. It holds values of the target, and no grant, mask
-- or row filter of the target covers it. So nobody reads it but a run of the pipeline that fills the target: the
-- database hides its row from the application role unless the transaction names the target, which only the catalog
-- calls of such a run do. An older binary, which knows nothing of the column, is bound by the same policy.
SET lock_timeout = '5s';

-- The target's id. No foreign key: a purge removes the two rows in any order.
-- NOT VALID, so that the lock is held only for the catalog change; 20270101150100 validates it.
ALTER TABLE objects
    ADD COLUMN helper_of uuid,
    ADD CONSTRAINT objects_helper_is_a_table
        CHECK (helper_of IS NULL OR (kind = 'table' AND helper_of <> id)) NOT VALID;
-- One live helper for each target. Not CONCURRENTLY: no row has one yet, so the index is empty.
CREATE UNIQUE INDEX objects_live_helper ON objects (org_id, workspace_id, helper_of)
    WHERE helper_of IS NOT NULL AND deleted_at IS NULL;

-- RESTRICTIVE: it narrows `tenancy`, and alone it admits nothing. `krishiv.helpers` lists the targets whose helpers
-- the transaction may use. `all` is for the trigger below.
CREATE POLICY helper_hidden ON objects AS RESTRICTIVE FOR ALL TO krishiv_platform_app
    USING (helper_of IS NULL
           OR current_setting('krishiv.helpers', true) = 'all'
           OR helper_of::text = ANY (string_to_array(current_setting('krishiv.helpers', true), ',')))
    WITH CHECK (helper_of IS NULL
           OR current_setting('krishiv.helpers', true) = 'all'
           OR helper_of::text = ANY (string_to_array(current_setting('krishiv.helpers', true), ',')));

-- A helper lives with its target: a drop, an undrop, a purge, a rename, a move and a new owner of the target reach it
-- in the same transaction, whichever statement makes the change. Only a helper that shares the target's `deleted_at`
-- follows: one that a full refresh dropped earlier stays in the trash until its own time is over.
CREATE FUNCTION objects_helper_follows()
RETURNS trigger
LANGUAGE plpgsql
SET search_path = pg_catalog, public, pg_temp
AS $fn$
DECLARE
    before text := current_setting('krishiv.helpers', true);
BEGIN
    PERFORM set_config('krishiv.helpers', 'all', true);
    UPDATE objects SET
        schema_id = NEW.schema_id,
        name = '__spark_autocdc_aux_state_' || NEW.name,
        name_key = '__spark_autocdc_aux_state_' || NEW.name_key,
        owner_id = NEW.owner_id,
        deleted_at = NEW.deleted_at,
        deleted_by = NEW.deleted_by,
        purge_after = NEW.purge_after,
        purge_requested_at = NEW.purge_requested_at,
        updated_at = now(),
        version = version + 1
    WHERE org_id = NEW.org_id AND workspace_id = NEW.workspace_id AND helper_of = NEW.id
      AND deleted_at IS NOT DISTINCT FROM OLD.deleted_at;
    PERFORM set_config('krishiv.helpers', coalesce(before, ''), true);
    RETURN NULL;
END
$fn$;
REVOKE EXECUTE ON FUNCTION objects_helper_follows() FROM PUBLIC;

CREATE TRIGGER objects_helper_follows
    AFTER UPDATE OF schema_id, name, name_key, owner_id, deleted_at, deleted_by, purge_after, purge_requested_at ON objects
    FOR EACH ROW
    WHEN (NEW.helper_of IS NULL AND NEW.kind IN ('table', 'streaming_table')
          AND (OLD.schema_id, OLD.name, OLD.name_key, OLD.owner_id, OLD.deleted_at, OLD.deleted_by, OLD.purge_after,
               OLD.purge_requested_at)
              IS DISTINCT FROM
              (NEW.schema_id, NEW.name, NEW.name_key, NEW.owner_id, NEW.deleted_at, NEW.deleted_by, NEW.purge_after,
               NEW.purge_requested_at))
    EXECUTE FUNCTION objects_helper_follows();

-- What the live version says about the dataset's AUTO CDC flow; all null for a dataset without one. A run of the
-- pipeline may use the helper of `table_id` only while `auto_cdc_type` is set.
ALTER TABLE pipeline_datasets
    ADD COLUMN auto_cdc_type smallint CHECK (auto_cdc_type IN (1, 2)),
    ADD COLUMN auto_cdc_keys text[],
    ADD COLUMN auto_cdc_sequence text;
