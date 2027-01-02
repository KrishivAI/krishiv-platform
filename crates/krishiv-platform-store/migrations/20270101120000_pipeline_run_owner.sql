-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI

-- A pipeline may change its owner, and nothing is to use the rights of a new owner who has not agreed.
SET lock_timeout = '5s';

-- The pipeline's owner when the run was asked for. NULL: a run of a server that did not write it.
ALTER TABLE updates ADD COLUMN owner_principal uuid;
-- When the run was found without the rights it needs while it was under way. It writes nothing from then on, also when its
-- owner gets them back. NULL: never, or a server that did not write it.
ALTER TABLE updates ADD COLUMN rights_lost_at timestamptz;
-- What the engine last said of a run that it is done with, as JSON, until the run is over here too: by then the engine may
-- be gone. Text, because an error in it can hold a character that jsonb refuses. NULL: it is not done, or a server that
-- did not write it found out.
ALTER TABLE updates ADD COLUMN engine_end text;
-- The owner for whom the engine was asked to start it, compared with the one that the engine has. NULL: an ask of a
-- server that compared nothing, so only the engine can say whom that run works for.
ALTER TABLE update_asks ADD COLUMN owner_principal uuid;
-- The pipeline's owner when the version's deploy began, whose rights its plan used. NULL: a deploy of a server that did
-- not write it, which only a person finishes.
ALTER TABLE pipeline_versions ADD COLUMN owner_principal uuid;

-- The dataset's table in the version that the run runs, stored when the run begins, so that lineage can be told after a
-- later deploy or the pipeline's deletion. NULL: it writes no table, or a server that did not store it.
ALTER TABLE table_refreshes ADD COLUMN target_table_id uuid;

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
-- The first deploy by a server of the version before makes such a pipeline active and leaves the column as it is. Its
-- owner was still not asked, so it waits for them. A server that knows the column clears it in the same statement.
CREATE FUNCTION pipelines_first_deploy_unasked()
RETURNS trigger
LANGUAGE plpgsql
SET search_path = pg_catalog, public, pg_temp
AS $fn$
BEGIN
    NEW.engine_state := 'awaiting_owner';
    NEW.owner_unasked := false;
    RETURN NEW;
END
$fn$;
REVOKE EXECUTE ON FUNCTION pipelines_first_deploy_unasked() FROM PUBLIC;
CREATE TRIGGER pipelines_first_deploy_unasked BEFORE UPDATE OF engine_state ON pipelines
    FOR EACH ROW WHEN (NEW.owner_unasked AND NEW.engine_state IS NOT NULL)
    EXECUTE FUNCTION pipelines_first_deploy_unasked();
-- The rows of before. Whoever made a pipeline is its first owner, so until now another one came only by a deactivation,
-- which asked nobody. Nothing says whether that owner resumed a deployed one since, so each of them is asked once more.
-- One that is its creator's may have been another's in between. Each change of owner raised its version, so it has at
-- least the third, and the deactivation of its creator raised theirs. Who was never deactivated may be asked too.
-- The owner of the tables is held to the policies too (FORCE) and names no workspace here.
ALTER TABLE pipelines NO FORCE ROW LEVEL SECURITY;
ALTER TABLE principals NO FORCE ROW LEVEL SECURITY;
UPDATE pipelines p SET owner_unasked = p.engine_state IS NULL,
    engine_state = CASE WHEN p.engine_state IS NOT NULL THEN 'awaiting_owner' END
    WHERE p.owner_principal <> p.created_by
    OR (p.version > 2 AND NOT EXISTS (SELECT FROM principals c
        WHERE c.org_id = p.org_id AND c.id = p.created_by AND c.version = 1));
ALTER TABLE principals FORCE ROW LEVEL SECURITY;
ALTER TABLE pipelines FORCE ROW LEVEL SECURITY;
