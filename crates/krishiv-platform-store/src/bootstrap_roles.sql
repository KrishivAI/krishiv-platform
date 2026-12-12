-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv authors
-- The five database roles (roles.rs, BOOTSTRAP_SQL). `cargo xtask install-bundle` carries this text in install.sh.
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
END
$bootstrap$;
