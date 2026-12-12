-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv authors
-- The relay stamps the record tables (AU-T4c): a sequence a table, so each table's readers (the drop cursor, the
-- export) have their own order, and the index that keeps a stamping pass on the rows without a position. The
-- position role's grants are position_apply's, of the migrations that made the tables, and here the partition
-- column: without it in the statement every stamp would open and lock every day partition (the role reads a row's
-- time, never its content).
SET lock_timeout = '5s';

CREATE SEQUENCE query_history_position AS bigint;
CREATE SEQUENCE audit_records_position AS bigint;
CREATE SEQUENCE org_audit_records_position AS bigint;
CREATE SEQUENCE install_audit_records_position AS bigint;
GRANT USAGE ON SEQUENCE query_history_position, audit_records_position, org_audit_records_position,
    install_audit_records_position TO krishiv_platform_position;
GRANT SELECT (ended_at) ON query_history TO krishiv_platform_position;
GRANT SELECT (at) ON audit_records, org_audit_records, install_audit_records TO krishiv_platform_position;

CREATE INDEX query_history_unstamped ON query_history (insert_order) WHERE position IS NULL;
CREATE INDEX audit_records_unstamped ON audit_records (insert_order) WHERE position IS NULL;
CREATE INDEX org_audit_records_unstamped ON org_audit_records (insert_order) WHERE position IS NULL;
CREATE INDEX install_audit_records_unstamped ON install_audit_records (insert_order) WHERE position IS NULL;

-- A stamp is a second version of every record row, so a partition is vacuumed sooner than the default 20% (section
-- 6.4; the values are ours until the load test measures them). Storage settings are a partition's, never the
-- partitioned table's: the function sets them on each partition it makes, the loop below on those made before.
-- The indexes above and that loop lock every partition in this one transaction (about three locks a partition, near
-- 4,900 of the default 6,400 at 409 partitions a table; no installation is that old yet): a later migration that
-- walks the partitions does it in parts.
CREATE OR REPLACE FUNCTION records_partition_ensure()
RETURNS integer
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = pg_catalog, public, pg_temp
SET lock_timeout = '2s'
AS $fn$
DECLARE
    today constant date := (now() AT TIME ZONE 'UTC')::date;
    t record;
    d date;
    part text;
    made integer := 0;
BEGIN
    PERFORM pg_advisory_xact_lock(hashtext('records_partition_ensure'));
    FOR t IN SELECT tbl FROM records_partitioned_tables ORDER BY tbl LOOP
        FOR d IN SELECT generate_series(today - 8, today + 8, interval '1 day')::date LOOP
            part := format('%s_p%s', t.tbl, to_char(d, 'YYYYMMDD'));
            CONTINUE WHEN to_regclass(format('public.%I', part)) IS NOT NULL;
            EXECUTE format('CREATE TABLE public.%I PARTITION OF public.%I FOR VALUES FROM (%L) TO (%L) '
                           'WITH (autovacuum_vacuum_scale_factor = 0.02, autovacuum_vacuum_insert_scale_factor = 0.02)',
                           part, t.tbl, d::timestamp AT TIME ZONE 'UTC', (d + 1)::timestamp AT TIME ZONE 'UTC');
            EXECUTE format('ALTER TABLE public.%I ENABLE ROW LEVEL SECURITY', part);
            EXECUTE format('ALTER TABLE public.%I FORCE ROW LEVEL SECURITY', part);
            made := made + 1;
        END LOOP;
    END LOOP;
    RETURN made;
END
$fn$;

DO $do$
DECLARE
    part regclass;
BEGIN
    FOR part IN
        SELECT i.inhrelid::regclass
        FROM records_partitioned_tables t
        JOIN pg_inherits i ON i.inhparent = to_regclass(format('public.%I', t.tbl))
    LOOP
        EXECUTE format('ALTER TABLE %s SET (autovacuum_vacuum_scale_factor = 0.02, '
                       'autovacuum_vacuum_insert_scale_factor = 0.02)', part);
    END LOOP;
END
$do$;
