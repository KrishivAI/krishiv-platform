-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
-- A grant may have an end (ID1-e). Access ends at that time because the database hides the row from then on; the
-- housekeeping sweep that removes the row and sends the events comes later and is not what ends the access. An older
-- binary, which knows nothing of the column, is bound by the same policy.

SET lock_timeout = '5s';

-- Null: no end. A right to grant with an end would not end, since its holder could grant themself a permanent right
-- before it: MANAGE has none.
ALTER TABLE grants
    ADD COLUMN expires_at timestamptz,
    ADD CONSTRAINT grants_expires_after_granted CHECK (expires_at > granted_at),
    ADD CONSTRAINT grants_manage_has_no_end CHECK (expires_at IS NULL OR verb <> 'MANAGE');
-- The sweep's and the owner's deletes. Not CONCURRENTLY: no row has an end yet, so the index is empty.
CREATE INDEX grants_by_end ON grants (expires_at) WHERE expires_at IS NOT NULL;

-- The application role sees no lapsed row, whichever query reads. `statement_timestamp()`, not `now()`, which stands
-- still in a long transaction. RESTRICTIVE: it narrows `tenancy`, and alone it admits nothing.
CREATE POLICY unexpired ON grants AS RESTRICTIVE FOR SELECT TO krishiv_platform_app
    USING (expires_at IS NULL OR expires_at > statement_timestamp());

-- Row security is forced, so it binds the migration owner that runs the definers below. These two policies admit
-- lapsed rows of the settings' organization only: none of the functions can remove a live grant, whatever its text
-- says. The whole organization, because a principal's grants are in every workspace of it.
CREATE POLICY owner_select ON grants FOR SELECT TO krishiv_platform_owner
    USING (org_id = nullif(current_setting('krishiv.org_id', true), '')::uuid
           AND expires_at <= statement_timestamp());
CREATE POLICY owner_delete ON grants FOR DELETE TO krishiv_platform_owner
    USING (org_id = nullif(current_setting('krishiv.org_id', true), '')::uuid
           AND expires_at <= statement_timestamp());

-- Removes one object's lapsed grants, in the organization and workspace of the settings, and answers them in id
-- order. The caller holds the object's `grant_versions` row and records what it is answered.
CREATE FUNCTION grants_lapse(of_type text, of_id text)
RETURNS TABLE (id uuid, verb text, kind text, grantee_id uuid, granted_by uuid, expires_at timestamptz)
LANGUAGE sql
SECURITY DEFINER
SET search_path = pg_catalog, public, pg_temp
AS $fn$
    WITH gone AS (
        DELETE FROM grants g
        WHERE g.org_id = nullif(current_setting('krishiv.org_id', true), '')::uuid
          AND g.workspace_id = nullif(current_setting('krishiv.workspace_id', true), '')::uuid
          AND g.object_type = of_type AND g.object_id = of_id
          AND g.expires_at <= statement_timestamp()
        RETURNING g.id, g.verb, g.kind, g.grantee_id, g.granted_by, g.expires_at)
    SELECT gone.id, gone.verb, gone.kind, gone.grantee_id, gone.granted_by, gone.expires_at FROM gone ORDER BY gone.id
$fn$;
REVOKE EXECUTE ON FUNCTION grants_lapse(text, text) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION grants_lapse(text, text) TO krishiv_platform_app;

-- A foreign key and a unique index see the rows the policy hides. Two triggers remove them where they would stand in
-- the way, for every writer and for an older binary too. Nobody calls the functions, so nobody may execute them.

-- A principal's delete: its lapsed grants, in every workspace. Its own delete is the record of them.
CREATE FUNCTION principals_lapsed_grants()
RETURNS trigger
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = pg_catalog, public, pg_temp
AS $fn$
BEGIN
    DELETE FROM grants g
    WHERE g.org_id = OLD.org_id AND g.grantee_id = OLD.id AND g.expires_at <= statement_timestamp();
    RETURN OLD;
END
$fn$;
REVOKE EXECUTE ON FUNCTION principals_lapsed_grants() FROM PUBLIC;
CREATE TRIGGER principals_lapsed_grants BEFORE DELETE ON principals
    FOR EACH ROW EXECUTE FUNCTION principals_lapsed_grants();

-- A new grant: the lapsed row with its key. Without this an insert with ON CONFLICT DO NOTHING meets the hidden row
-- and reports a grant that does not exist.
CREATE FUNCTION grants_lapsed_key()
RETURNS trigger
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = pg_catalog, public, pg_temp
AS $fn$
BEGIN
    DELETE FROM grants g
    WHERE g.org_id = NEW.org_id AND g.workspace_id = NEW.workspace_id
      AND g.object_type = NEW.object_type AND g.object_id = NEW.object_id
      AND g.verb = NEW.verb AND g.kind = NEW.kind AND g.grantee_id = NEW.grantee_id
      AND g.expires_at <= statement_timestamp();
    RETURN NEW;
END
$fn$;
REVOKE EXECUTE ON FUNCTION grants_lapsed_key() FROM PUBLIC;
CREATE TRIGGER grants_lapsed_key BEFORE INSERT ON grants
    FOR EACH ROW EXECUTE FUNCTION grants_lapsed_key();
