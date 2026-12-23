-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
SET lock_timeout = '5s';

-- records_partition_drop() again, now holding legal holds still while it drops. Grants and attributes are those
-- it was made with.
CREATE OR REPLACE FUNCTION records_partition_drop(tbl text, day date)
RETURNS text
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = pg_catalog, public, pg_temp
SET lock_timeout = '2s'
AS $fn$
DECLARE
    today constant date := (now() AT TIME ZONE 'UTC')::date;
    t public.records_partitioned_tables;
    -- The partition's quoted name as text, never a regclass printed later: a drop of the same day that commits in
    -- between makes a name raise undefined_table (answered absent), where a regclass would print a bare OID.
    part text;
    oldest date;
    held boolean;
    n bigint;
BEGIN
    SELECT * INTO t FROM public.records_partitioned_tables r WHERE r.tbl = records_partition_drop.tbl;
    IF NOT FOUND THEN
        RETURN 'unknown';
    END IF;
    SELECT format('public.%I', c.relname) INTO part
    FROM pg_inherits i JOIN pg_class c ON c.oid = i.inhrelid
    WHERE i.inhparent = format('public.%I', t.tbl)::regclass
      AND (substring(pg_get_expr(c.relpartbound, c.oid) FROM $re$FROM \('([^']+)'\)$re$)::timestamptz
              AT TIME ZONE 'UTC')::date = records_partition_drop.day;
    IF part IS NULL THEN
        RETURN 'absent';
    END IF;
    oldest := public.records_oldest_kept(t, today);
    IF oldest IS NULL OR records_partition_drop.day >= oldest THEN
        RETURN 'kept';
    END IF;
    BEGIN
        -- Holds stay as they are until the drop commits: one placed or lifted meanwhile waits, and one already
        -- being placed is waited for. Taken before the parent's lock, the order a placement takes them in (the
        -- hold's row, then its audit record). Then the period is read again, in a new snapshot.
        LOCK TABLE public.legal_holds IN SHARE MODE;
        oldest := public.records_oldest_kept(t, today);
        IF oldest IS NULL OR records_partition_drop.day >= oldest THEN
            RETURN 'kept';
        END IF;
        EXECUTE format('ALTER TABLE public.%I DETACH PARTITION %s', t.tbl, part);
        EXECUTE format('ALTER TABLE %s NO FORCE ROW LEVEL SECURITY', part);
        IF t.export_cursor = 'workspace' THEN
            EXECUTE format($q$SELECT EXISTS (
                SELECT 1 FROM %s r
                LEFT JOIN public.system_exports x
                    ON x.org_id = r.org_id AND x.workspace_id = r.workspace_id AND x.table_name = %L
                LEFT JOIN public.records_holder_days(%L, 'workspace', false) w
                    ON w.org_id = r.org_id AND w.workspace_id = r.workspace_id
                LEFT JOIN public.records_holder_days(%L, 'workspace', false) o
                    ON o.org_id = r.org_id AND o.workspace_id IS NULL
                WHERE (r.position IS NULL OR x.org_id IS NULL OR x.position IS NULL OR r.position > x.position)
                  AND (coalesce(w.days, o.days) IS NULL OR %L::date >= %L::date - coalesce(w.days, o.days)))$q$,
                part, t.tbl, t.class, t.class, records_partition_drop.day, today) INTO held;
        ELSIF t.export_cursor = 'organization' THEN
            EXECUTE format($q$SELECT EXISTS (
                SELECT 1 FROM %s r
                LEFT JOIN public.org_audit_exports x ON x.org_id = r.org_id AND x.target = 'iceberg'
                LEFT JOIN public.records_holder_days(%L, 'organization', false) o ON o.org_id = r.org_id
                WHERE (r.position IS NULL OR x.org_id IS NULL OR x.position IS NULL OR r.position > x.position)
                  AND (o.days IS NULL OR %L::date >= %L::date - o.days))$q$,
                part, t.class, records_partition_drop.day, today) INTO held;
        ELSE
            held := false;
        END IF;
        IF held THEN
            RAISE EXCEPTION 'unexported' USING ERRCODE = 'KR001';
        END IF;
        EXECUTE format('SELECT count(*) FROM %s', part) INTO n;
        INSERT INTO public.install_audit_records (at, id, source, action, outcome, details)
        VALUES (clock_timestamp(), gen_random_uuid(), 'platform', 'records.partition_drop', 'allowed',
                jsonb_build_object('table', t.tbl, 'partition_day', records_partition_drop.day, 'rows', n));
        EXECUTE format('DROP TABLE %s', part);
    EXCEPTION
        WHEN lock_not_available THEN
            RETURN 'busy';
        -- A drop of the same day that committed while this one waited for the parent's lock: the partition named
        -- above is gone.
        WHEN undefined_table THEN
            RETURN 'absent';
        WHEN SQLSTATE 'KR001' THEN
            RETURN 'unexported';
    END;
    RETURN 'dropped';
END
$fn$;
