-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv authors
-- A summary of failed sign-ins with no organization carries the action of the rows it summarizes,
-- `session.sign_in` (the route's one action), so a reader filtering by action finds every denial in a row or
-- a summary (section 5.4). Only the action changes from 20261130110000_records_audit.sql.
SET lock_timeout = '5s';

CREATE OR REPLACE FUNCTION install_denial_sweep(batch integer)
RETURNS integer
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = pg_catalog, public, pg_temp
AS $fn$
DECLARE
    swept integer;
BEGIN
    IF batch IS NULL OR batch < 1 OR batch > 10000 THEN
        RAISE EXCEPTION 'install_denial_sweep: batch is 1 to 10000, not %', batch
            USING ERRCODE = 'invalid_parameter_value';
    END IF;
    WITH due AS (
        SELECT c.key_hash, c.minute FROM install_denial_counts c
        WHERE c.minute <= clock_timestamp() - interval '3 minutes'
        ORDER BY c.minute, c.key_hash
        LIMIT batch
        FOR UPDATE SKIP LOCKED
    ), gone AS (
        DELETE FROM install_denial_counts c USING due
        WHERE c.key_hash = due.key_hash AND c.minute = due.minute
        RETURNING c.*
    ), summaries AS (
        INSERT INTO install_audit_records (at, id, source, client_ip, action, outcome, reason_class, details,
                                           repeat_count)
        SELECT clock_timestamp(), gen_random_uuid(), 'platform', g.source_address, 'session.sign_in', 'denied',
               'many_attempts',
               jsonb_strip_nulls(jsonb_build_object(
                   'minute', g.minute, 'key_level', g.key_level, 'name_hash', encode(g.name_hash, 'hex'),
                   'last_record_id', g.last_record_id)),
               g.count - g.rows_written
        FROM gone g WHERE g.count > g.rows_written
    )
    SELECT count(*)::integer INTO swept FROM gone;
    RETURN swept;
END
$fn$;
REVOKE EXECUTE ON FUNCTION install_denial_sweep(integer) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION install_denial_sweep(integer) TO krishiv_platform_xorg;
