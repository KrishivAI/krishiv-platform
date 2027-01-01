-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
-- The five database roles and the backup role (roles.rs, BOOTSTRAP_SQL). `cargo xtask install-bundle` carries this text in install.sh.
DO $bootstrap$
DECLARE
    r text;
BEGIN
    FOREACH r IN ARRAY ARRAY['krishiv_platform_owner', 'krishiv_platform_app', 'krishiv_platform_xorg',
                             'krishiv_platform_housekeeping', 'krishiv_platform_position'] LOOP
        IF NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = r) THEN
            EXECUTE format('CREATE ROLE %I LOGIN NOSUPERUSER NOBYPASSRLS NOCREATEDB NOCREATEROLE NOINHERIT', r);
        END IF;
    END LOOP;
    -- The backup role reads every row of every organization and writes nothing. Giving BYPASSRLS and
    -- pg_read_all_data takes rights that an admin who is not a superuser may lack: the block then undoes the role and
    -- the five above stay. Run this text again as an admin with both rights to add it later.
    -- It cannot log in: pg_read_all_data also reads the password hashes in pg_authid, so the login comes with the
    -- password, when backups are set up.
    IF NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = 'krishiv_platform_backup') THEN
        BEGIN
            CREATE ROLE krishiv_platform_backup
                NOLOGIN NOSUPERUSER BYPASSRLS NOCREATEDB NOCREATEROLE INHERIT;
            GRANT pg_read_all_data TO krishiv_platform_backup;
        EXCEPTION WHEN insufficient_privilege THEN
            RAISE NOTICE 'the role krishiv_platform_backup was not made, so backups cannot be set up: %', SQLERRM;
        END;
    END IF;
END
$bootstrap$;
