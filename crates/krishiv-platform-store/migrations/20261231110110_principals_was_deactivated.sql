-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
-- principals.was_deactivated: whether the principal has ever been deactivated. A new invitation of such a person is not
-- emailed: `pending` again after a reactivation, they keep their roles and objects, and the stored address may no
-- longer be theirs. Nothing else on the row or beside it says so for good: sessions and invitations are deleted, also
-- by a restore.
SET lock_timeout = '5s';

ALTER TABLE principals ADD COLUMN was_deactivated boolean NOT NULL DEFAULT false;

-- A trigger sets it, for every writer and for an older binary too. Nobody calls the function, so nobody may execute it.
CREATE FUNCTION principals_was_deactivated()
RETURNS trigger
LANGUAGE plpgsql
SET search_path = pg_catalog, public, pg_temp
AS $fn$
BEGIN
    NEW.was_deactivated := true;
    RETURN NEW;
END
$fn$;
REVOKE EXECUTE ON FUNCTION principals_was_deactivated() FROM PUBLIC;
CREATE TRIGGER principals_was_deactivated BEFORE UPDATE OF state ON principals
    FOR EACH ROW WHEN (NEW.state = 'deactivated') EXECUTE FUNCTION principals_was_deactivated();

-- The rows of before. Every deactivation raised the version, and so did a rename, so a `pending` person of a later
-- version than the first may have been deactivated and counts as such: the admin still gets the link. The owner of the
-- tables is held to the policies too (FORCE) and names no organization here, so they are lifted for this one statement.
ALTER TABLE principals NO FORCE ROW LEVEL SECURITY;
UPDATE principals SET was_deactivated = true
WHERE state = 'deactivated' OR (state = 'pending' AND version > 1);
ALTER TABLE principals FORCE ROW LEVEL SECURITY;
