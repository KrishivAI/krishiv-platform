-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI

-- A pipeline may change its owner, and nothing is to use the rights of a new owner who has not agreed.
SET lock_timeout = '5s';

-- The pipeline's owner when the run was asked for. NULL: a run of a server that did not write it.
ALTER TABLE updates ADD COLUMN owner_principal uuid;

-- It got another owner before its first deploy: a deploy by anybody else leaves it waiting for that owner. A deployed
-- one waits with its state, 'awaiting_owner'.
ALTER TABLE pipelines ADD COLUMN owner_unasked boolean NOT NULL DEFAULT false;
-- A trigger makes both wait, for a server of the version before that still runs after this migration, and for whatever
-- else changes the owner. Nobody calls the function, so nobody may execute it.
CREATE FUNCTION pipelines_owner_unasked()
RETURNS trigger
LANGUAGE plpgsql
SET search_path = pg_catalog, public, pg_temp
AS $fn$
BEGIN
    NEW.owner_unasked := NEW.engine_state IS NULL;
    IF NEW.engine_state IS NOT NULL THEN
        NEW.engine_state := 'awaiting_owner';
    END IF;
    RETURN NEW;
END
$fn$;
REVOKE EXECUTE ON FUNCTION pipelines_owner_unasked() FROM PUBLIC;
CREATE TRIGGER pipelines_owner_unasked BEFORE UPDATE OF owner_principal ON pipelines
    FOR EACH ROW WHEN (NEW.owner_principal <> OLD.owner_principal)
    EXECUTE FUNCTION pipelines_owner_unasked();
-- The rows of before. Whoever made a pipeline is its first owner, so until now another one came only by a deactivation, which asked nobody.
-- Nothing says whether that owner resumed a deployed one since, so each of them is asked once more.
-- The owner of the tables is held to the policies too (FORCE) and names no workspace here.
ALTER TABLE pipelines NO FORCE ROW LEVEL SECURITY;
UPDATE pipelines SET owner_unasked = engine_state IS NULL,
    engine_state = CASE WHEN engine_state IS NOT NULL THEN 'awaiting_owner' END
    WHERE owner_principal <> created_by;
ALTER TABLE pipelines FORCE ROW LEVEL SECURITY;
