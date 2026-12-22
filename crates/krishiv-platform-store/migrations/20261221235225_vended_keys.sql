-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv authors
-- `vended_keys`: a row per storage key that was cut, written before the key is handed out. A later hand-out of the same key from the cutter's cache adds
-- to its row's `handouts`. No part of a key is here: `key_id` is the platform's own name for it.
--
-- No foreign key to the organization, the workspace or the object: the rows outlive all three and leave only with
-- their month, one year after it ended.
SET lock_timeout = '5s';

CREATE TABLE vended_keys (
    org_id uuid NOT NULL,
    -- When the key was cut, by `platformd`'s clock; the same on each of its hand-outs.
    at timestamptz NOT NULL,
    key_id uuid NOT NULL,
    -- Hand-outs from the cache; the cut itself is not one.
    handouts bigint NOT NULL DEFAULT 0 CHECK (handouts >= 0),
    last_handed_at timestamptz,
    -- Public ids, with their prefix, as the request named them.
    principal_id text NOT NULL,
    object_id text NOT NULL,
    mode text NOT NULL CHECK (mode IN ('read', 'write', 'write_files', 'delete_files', 'file_copy', 'version_copy',
                                       'git_sides', 'commit', 'maintain', 'keeper', 'purge_org', 'net_restore',
                                       'purged_check')),
    prefix text NOT NULL,
    -- A table write's id (EN-S1), the tag and the share a read came through: null until their callers exist.
    write_id uuid,
    tag_org uuid,
    via_share uuid,
    expires_at timestamptz NOT NULL,
    compute_member text,
    support_id text NOT NULL,
    PRIMARY KEY (org_id, at, key_id),
    CHECK (expires_at > at),
    CHECK ((handouts = 0) = (last_handed_at IS NULL))
) PARTITION BY RANGE (at);
-- The cross-organization role has no work on these rows: it reads whose they are and when, and writes nothing.
SELECT tenancy_apply('vended_keys', 'organization', 'org_id', ARRAY['org_id', 'at']);
-- A record is not edited: the application role counts hand-outs on it and changes nothing else, and only the drop of
-- a month removes it (the testkit's `APP_KEEPS`).
REVOKE UPDATE, DELETE ON vended_keys FROM krishiv_platform_app;
GRANT UPDATE (handouts, last_handed_at) ON vended_keys TO krishiv_platform_app;
-- The drop below runs as the owner and looks for held organizations and counts the rows before it locks anything.
CREATE POLICY owner_read ON vended_keys FOR SELECT TO krishiv_platform_owner USING (true);

-- Makes the missing month partitions from last month through two months ahead (UTC months on the database's clock),
-- as records_partition_ensure() makes days: forced row security, no policy and no grant of their own. Not a row of
-- records_partitioned_tables, whose partitions are days and whose drop follows the export's position. Answers the
-- number made.
CREATE FUNCTION vended_keys_partition_ensure()
RETURNS integer
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = pg_catalog, public, pg_temp
SET lock_timeout = '2s'
AS $fn$
DECLARE
    this_month constant timestamp := date_trunc('month', now() AT TIME ZONE 'UTC');
    m timestamp;
    part text;
    made integer := 0;
BEGIN
    PERFORM pg_advisory_xact_lock(hashtext('vended_keys_partition_ensure'));
    FOR m IN SELECT generate_series(this_month - interval '1 month', this_month + interval '2 months',
                                    interval '1 month') LOOP
        part := format('vended_keys_p%s', to_char(m, 'YYYYMM'));
        CONTINUE WHEN to_regclass(format('public.%I', part)) IS NOT NULL;
        EXECUTE format('CREATE TABLE public.%I PARTITION OF public.vended_keys FOR VALUES FROM (%L) TO (%L)',
                       part, m AT TIME ZONE 'UTC', (m + interval '1 month') AT TIME ZONE 'UTC');
        EXECUTE format('ALTER TABLE public.%I ENABLE ROW LEVEL SECURITY', part);
        EXECUTE format('ALTER TABLE public.%I FORCE ROW LEVEL SECURITY', part);
        made := made + 1;
    END LOOP;
    RETURN made;
END
$fn$;
REVOKE EXECUTE ON FUNCTION vended_keys_partition_ensure() FROM PUBLIC;
GRANT EXECUTE ON FUNCTION vended_keys_partition_ensure() TO krishiv_platform_housekeeping;

-- Drops the oldest month that ended a year ago or longer, with its records.partition_drop record in one transaction.
-- A month with a key of an organization under a legal hold stays until a run after the hold is lifted (storage.md
-- section 9.3): the rows are the only record of who could read what. The first run that leaves it writes a `denied`
-- record, and a comment on the partition keeps the hourly runs after it from writing more.
--
-- Every key waits for the parent's lock, so nothing is read under it but the hold once more: the holds are looked up
-- first, one probe of the primary key each, and a held month is left there, with no lock taken. The rows are counted
-- before the lock too: nothing adds a row to a month that ended a year ago.
-- Answers dropped, busy (lock_timeout, or another run) or absent (no month is due, or every one that is, is held).
CREATE FUNCTION vended_keys_partition_drop()
RETURNS text
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = pg_catalog, public, pg_temp
SET lock_timeout = '2s'
AS $fn$
DECLARE
    -- The partition's quoted name as text, as in records_partition_drop().
    part text;
    starts timestamptz;
    ends timestamptz;
    n bigint;
    held boolean;
    about jsonb;
BEGIN
  -- One run at a time: two would each read the table and then wait for the other to lock it.
  IF NOT pg_try_advisory_xact_lock(hashtext('vended_keys_partition_drop')) THEN
      RETURN 'busy';
  END IF;
  FOR part, starts, ends IN
    SELECT format('public.%I', p.relname), p.from_at, p.to_at
    FROM (SELECT c.relname,
                 substring(pg_get_expr(c.relpartbound, c.oid) FROM $re$FROM \('([^']+)'\)$re$)::timestamptz AS from_at,
                 substring(pg_get_expr(c.relpartbound, c.oid) FROM $re$TO \('([^']+)'\)$re$)::timestamptz AS to_at
          FROM pg_inherits i JOIN pg_class c ON c.oid = i.inhrelid
          WHERE i.inhparent = 'public.vended_keys'::regclass) p
    WHERE (p.to_at AT TIME ZONE 'UTC') + interval '1 year' <= now() AT TIME ZONE 'UTC'
    ORDER BY p.from_at
  LOOP
    BEGIN
        -- Through the parent, whose owner_read policy lets this function see the rows.
        held := EXISTS (
            SELECT 1 FROM public.legal_holds h
            WHERE h.lifted_at IS NULL
              AND EXISTS (SELECT 1 FROM public.vended_keys v
                          WHERE v.org_id = h.org_id AND v.at >= starts AND v.at < ends));
        CONTINUE WHEN held AND obj_description(part::regclass, 'pg_class') IS NOT NULL;
        SELECT count(*) INTO n FROM public.vended_keys v WHERE v.at >= starts AND v.at < ends;
        about := jsonb_build_object('table', 'vended_keys', 'partition_month',
                                    to_char(starts AT TIME ZONE 'UTC', 'YYYY-MM'), 'rows', n);
        IF held THEN
            EXECUTE format('COMMENT ON TABLE %s IS %L', part, 'kept past its year: legal hold');
            INSERT INTO public.install_audit_records (at, id, source, action, outcome, reason_class, details)
            VALUES (clock_timestamp(), gen_random_uuid(), 'platform', 'records.partition_drop', 'denied',
                    'legal_hold', about);
            CONTINUE;
        END IF;
        EXECUTE format('ALTER TABLE public.vended_keys DETACH PARTITION %s', part);
        EXECUTE format('ALTER TABLE %s NO FORCE ROW LEVEL SECURITY', part);
        -- A placement holds its organization's lock (records/settings.rs, HOLD_LOCK) until it commits. Shared here
        -- until the drop commits, so a hold is either seen by the look below or placed after the month is gone.
        EXECUTE format('SELECT pg_advisory_xact_lock_shared(hashtextextended(%L || o.org_id::text, 0))
                            FROM (SELECT DISTINCT org_id FROM %s ORDER BY org_id) o', 'krishiv.legal_hold:', part);
        -- A hold placed since the look above.
        EXECUTE format('SELECT EXISTS (SELECT 1 FROM public.legal_holds h WHERE h.lifted_at IS NULL
                            AND EXISTS (SELECT 1 FROM %s v WHERE v.org_id = h.org_id))', part) INTO held;
        IF held THEN
            -- Undoes the two ALTERs above: the month stays where it was, and the next run records the hold. This run
            -- goes on, and may still drop a later month.
            RAISE EXCEPTION 'held' USING ERRCODE = 'KH001';
        END IF;
        INSERT INTO public.install_audit_records (at, id, source, action, outcome, details)
        VALUES (clock_timestamp(), gen_random_uuid(), 'platform', 'records.partition_drop', 'allowed', about);
        EXECUTE format('DROP TABLE %s', part);
    EXCEPTION
        WHEN lock_not_available THEN
            RETURN 'busy';
        -- Another run dropped it while this one waited for the parent's lock.
        WHEN undefined_table THEN
            RETURN 'absent';
        WHEN SQLSTATE 'KH001' THEN
            CONTINUE;
    END;
    RETURN 'dropped';
  END LOOP;
  RETURN 'absent';
END
$fn$;
REVOKE EXECUTE ON FUNCTION vended_keys_partition_drop() FROM PUBLIC;
GRANT EXECUTE ON FUNCTION vended_keys_partition_drop() TO krishiv_platform_housekeeping;

SELECT vended_keys_partition_ensure();
