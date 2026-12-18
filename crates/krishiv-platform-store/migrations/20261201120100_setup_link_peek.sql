-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv authors
-- `GET /api/v1/auth/setup/{code}`: what the setup page shows before the form is sent. The application role reads no
-- row of `setup_links`; this function answers a live link's kind and end for the SHA-256 of its secret, and nothing
-- for an unknown, used or expired one, so a peek cannot list or tell links apart. It never marks the link used
-- (`setup_link_redeem` does).
SET lock_timeout = '5s';
CREATE FUNCTION setup_link_peek(link_hash bytea)
RETURNS TABLE (kind text, expires_at timestamptz)
LANGUAGE sql
SECURITY DEFINER
SET search_path = pg_catalog, public, pg_temp
AS $fn$
    SELECT l.kind, l.expires_at FROM setup_links l
    WHERE l.hash = link_hash AND l.used_at IS NULL AND l.expires_at > clock_timestamp()
$fn$;
REVOKE EXECUTE ON FUNCTION setup_link_peek(bytea) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION setup_link_peek(bytea) TO krishiv_platform_app;
