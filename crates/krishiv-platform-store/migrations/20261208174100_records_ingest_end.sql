-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv authors
--
-- records_ingest_end (AU-T2 slice 2): the engine end's `query_history` row takes the statement text,
-- `submitted_at`, `started_at` and the "who" columns from the query's live row, which the cross-organization role
-- may not read. `query_history_end()` reads them as the owner, under the holder only, and never returns them.
-- Item 2 (section 12 row "Live query events"): `query.state` is written in the transaction that changes a live
-- row's state, as the cross-organization role, so that role gets the per-query counter `query_live.state_seq` and
-- an `outbox` insert of the content columns.
--
-- The one exception to `position_apply` (20261128180000_store_outbox.sql), whose comment says the
-- cross-organization role "loses INSERT and UPDATE" on a positioned table: on `outbox` it gets INSERT on the same
-- columns the application role gets (every column but `insert_order`, `position` and `positioned_at`), so it can
-- never write a position or use OVERRIDING SYSTEM VALUE. That migration is applied and cannot change; this header
-- and `api.md` section 3 row `outbox` say it.

SET lock_timeout = '5s';

-- `query.state`'s per-query counter, the outbox `seq` (section 12): raised by one in the statement that changes the
-- row's state (the ingest writer, the interval close, the sweep) and returned by it, so a query's events are 1, 2, 3
-- with no hole whatever the engine's bus-wide `seq` is. Not content: the role reads and writes it.
ALTER TABLE query_live ADD COLUMN state_seq bigint NOT NULL DEFAULT 0 CHECK (state_seq >= 0);
GRANT SELECT (state_seq), INSERT (state_seq), UPDATE (state_seq) ON query_live TO krishiv_platform_xorg;
-- The interval close and the sweep end one member's rows (`WHERE ... member_id = ... AND state IN (...)`): an id,
-- not content.
GRANT SELECT (member_id) ON query_live TO krishiv_platform_xorg;

-- The outbox insert through `outbox::append_holder` (organization and workspace from the holder's settings, never an
-- argument): the content columns only, exactly the application role's list.
DO $grant$
BEGIN
    EXECUTE format('GRANT INSERT (%s) ON outbox TO krishiv_platform_xorg', (
        SELECT string_agg(quote_ident(attname), ', ' ORDER BY attnum) FROM pg_attribute
        WHERE attrelid = 'outbox'::regclass AND attnum > 0 AND NOT attisdropped
          AND attname NOT IN ('insert_order', 'position', 'positioned_at')));
END
$grant$;

-- query_live is forced row security, so the definer below needs a policy: the holder's rows only, with tenancy's
-- expression; an unset setting reaches none. No other owner policy on query_live.
CREATE POLICY owner_select ON query_live FOR SELECT TO krishiv_platform_owner
    USING (org_id = nullif(current_setting('krishiv.org_id', true), '')::uuid
           AND workspace_id = nullif(current_setting('krishiv.workspace_id', true), '')::uuid);

-- Inserts the end's `query_history` row of one query: `new_row` holds what the end event gives (no key and none of
-- the relay's columns, else 22023); each of the live row's content columns below fills a column `new_row` leaves
-- unset (a JSON null is no value); a column neither gives takes its default. Reads the live row only where it is
-- `ended` at `new_row`'s `seq` (the engine's end), or, when `new_row`'s `seq` is null (the platform's end: the
-- interval close, the sweep), only where it is `ended` with `ended_by = 'platform'` at `new_row`'s `ended_at`: the
-- caller ends it in the same transaction first (the order rule of the design note's item 1), so a call without
-- that write finds nothing. Answers false, and inserts nothing, when the holder
-- has no such row (false is the caller's error: the writer fails the batch). A second call for the same key and
-- `ended_at` is a unique violation, never a second row. Never answers content.
CREATE FUNCTION query_history_end(org uuid, workspace uuid, compute text, session text, query text, new_row jsonb)
RETURNS boolean
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = pg_catalog, public, pg_temp
AS $fn$
DECLARE
    fixed constant text[] := ARRAY['org_id', 'workspace_id', 'compute_id', 'session_id', 'query_id',
                                   'insert_order', 'position', 'positioned_at'];
    from_live constant text[] := ARRAY['principal_id', 'principal_name', 'principal_kind', 'actor_id',
                                       'actor_name', 'actor_kind', 'statement_class', 'statement_text',
                                       'submitted_at', 'started_at', 'job_id', 'job_run_id', 'task_key',
                                       'space_id'];
    content text[];
    live jsonb;
    given jsonb;
    merged jsonb;
    bad text;
BEGIN
    IF org IS NULL OR workspace IS NULL OR compute IS NULL OR session IS NULL OR query IS NULL
       OR new_row IS NULL OR jsonb_typeof(new_row) <> 'object' THEN
        RAISE EXCEPTION 'query_history_end: the key is set and new_row is an object'
            USING ERRCODE = 'invalid_parameter_value';
    END IF;
    SELECT array_agg(attname::text ORDER BY attnum) INTO content FROM pg_attribute
    WHERE attrelid = 'query_history'::regclass AND attnum > 0 AND NOT attisdropped AND attname <> ALL (fixed);
    SELECT k INTO bad FROM jsonb_object_keys(new_row) k WHERE k <> ALL (content) ORDER BY k LIMIT 1;
    IF bad IS NOT NULL THEN
        RAISE EXCEPTION 'query_history_end: % is not a content column', bad
            USING ERRCODE = 'invalid_parameter_value';
    END IF;
    SELECT (SELECT coalesce(jsonb_object_agg(e.key, e.value), '{}'::jsonb)
            FROM jsonb_each(to_jsonb(l)) e WHERE e.value <> 'null'::jsonb AND e.key = ANY (from_live))
    INTO live
    FROM query_live l
    WHERE l.org_id = org AND l.workspace_id = workspace AND l.compute_id = compute AND l.session_id = session
      AND l.query_id = query AND l.state = 'ended'
      AND CASE WHEN new_row ->> 'seq' IS NULL
               THEN l.ended_by = 'platform' AND l.ended_at = (new_row ->> 'ended_at')::timestamptz
               ELSE l.seq = (new_row ->> 'seq')::bigint END;
    IF NOT FOUND THEN
        RETURN false;
    END IF;
    given := (SELECT coalesce(jsonb_object_agg(e.key, e.value), '{}'::jsonb)
              FROM jsonb_each(new_row) e WHERE e.value <> 'null'::jsonb);
    merged := live || given
              || jsonb_build_object('org_id', org, 'workspace_id', workspace, 'compute_id', compute,
                                    'session_id', session, 'query_id', query);
    EXECUTE format('INSERT INTO query_history (%1$s) SELECT %1$s FROM jsonb_populate_record(NULL::query_history, $1)',
                   (SELECT string_agg(quote_ident(c), ', ')
                    FROM unnest(ARRAY['org_id', 'workspace_id', 'compute_id', 'session_id', 'query_id']
                                || content) c
                    WHERE merged ? c))
        USING merged;
    RETURN true;
END
$fn$;
REVOKE EXECUTE ON FUNCTION query_history_end(uuid, uuid, text, text, text, jsonb) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION query_history_end(uuid, uuid, text, text, text, jsonb) TO krishiv_platform_xorg;

-- The `ended_at` of the newest `query_history` row of one query that the platform ended (`ended_by = 'platform'`,
-- the sweep's give-up or the interval close) at or before `before`, or null when the holder has none. The writer
-- asks it for an engine end whose live row housekeeping already deleted (8 days after the platform's end), and
-- replaces that row with `query_history_rewrite()`, so the query is listed once (section 4: an engine end that
-- arrives later replaces the platform's row). The bound: the writer asks only for an end newer than 8 days whose
-- live row (deleted 8 days after the platform's end) is gone, so the platform's row precedes the end; a platform
-- row after it is a later run of the same key, not this end's. A clock difference between the engine and the
-- database near the 8-day edge can put the platform's row after the end: the query is then listed twice (review of
-- 4b92f4d88, nit 3; rare, and never lost). Answers a time only, never content; the key's primary key index answers
-- it per partition.
CREATE FUNCTION query_history_platform_end(org uuid, workspace uuid, compute text, session text, query text,
                                           before timestamptz)
RETURNS timestamptz
LANGUAGE sql
STABLE
SECURITY DEFINER
SET search_path = pg_catalog, public, pg_temp
AS $fn$
    SELECT max(h.ended_at) FROM query_history h
    WHERE h.org_id = org AND h.workspace_id = workspace AND h.compute_id = compute AND h.session_id = session
      AND h.query_id = query AND h.ended_by = 'platform' AND h.ended_at <= before;
$fn$;
REVOKE EXECUTE ON FUNCTION query_history_platform_end(uuid, uuid, text, text, text, timestamptz) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION query_history_platform_end(uuid, uuid, text, text, text, timestamptz)
    TO krishiv_platform_xorg;
