-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv authors
--
-- install_authority_fingerprint (HQ1-2 (a), computes.md section 6.8): the install authority's root fingerprint is
-- kept in install_settings (key install_authority.root_sha256), which no retention ages out, so `platformd serve`
-- never makes a second authority once one is known. The application role sets it only through this function, in the
-- same transaction as the install_authority.create audit record: the key is fixed, the value is set once and never
-- changed (a second call returns the value already there).

SET lock_timeout = '5s';

CREATE FUNCTION install_authority_fingerprint_set(fingerprint text)
RETURNS text
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = pg_catalog, public, pg_temp
AS $fn$
BEGIN
    IF fingerprint !~ '^[0-9a-f]{64}$' THEN
        RAISE EXCEPTION 'not a SHA-256 fingerprint' USING ERRCODE = '22023';
    END IF;
    INSERT INTO install_settings (key, value, set_by)
    VALUES ('install_authority.root_sha256', fingerprint, 'platformd serve')
    ON CONFLICT (key) DO NOTHING;
    RETURN (SELECT value FROM install_settings WHERE key = 'install_authority.root_sha256');
END
$fn$;
REVOKE EXECUTE ON FUNCTION install_authority_fingerprint_set(text) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION install_authority_fingerprint_set(text) TO krishiv_platform_app;
