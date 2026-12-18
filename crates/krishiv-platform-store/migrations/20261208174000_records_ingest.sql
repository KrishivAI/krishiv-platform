-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv authors
--
-- records_ingest (AU-T2 slice 2): the grants the ingest loop writes with, as the cross-organization role under the
-- row's holder. That role reads no content column of either table: the late-Submitted fill and the engine end's
-- replace read the old `query_history` row only inside `query_history_rewrite()`, which never returns it.

SET lock_timeout = '5s';

-- query_live. `submitted_seen` is set by the upsert of a Submitted, so the fill of a late one asks
-- `WHERE NOT submitted_seen` instead of reading the columns it fills.
ALTER TABLE query_live ADD COLUMN submitted_seen boolean NOT NULL DEFAULT false;
-- What the upsert's condition (`excluded.seq > query_live.seq AND (query_live.state <> 'ended' OR excluded.state =
-- 'ended')`), its RETURNING and the history replace (the live `ended_at` finds the partition, `ended_by` says whose
-- end it was) read: states and times, no content.
GRANT SELECT (seq, state, ended_at, ended_by, submitted_seen) ON query_live TO krishiv_platform_xorg;
-- The upsert's insert: every column but `updated_at` (its default). Its update and the fill: every column but the
-- key and `member_id` (a query stays on its member).
DO $grant$
BEGIN
    EXECUTE format('GRANT INSERT (%s) ON query_live TO krishiv_platform_xorg', (
        SELECT string_agg(quote_ident(attname), ', ' ORDER BY attnum) FROM pg_attribute
        WHERE attrelid = 'query_live'::regclass AND attnum > 0 AND NOT attisdropped
          AND attname <> 'updated_at'));
    EXECUTE format('GRANT UPDATE (%s) ON query_live TO krishiv_platform_xorg', (
        SELECT string_agg(quote_ident(attname), ', ' ORDER BY attnum) FROM pg_attribute
        WHERE attrelid = 'query_live'::regclass AND attnum > 0 AND NOT attisdropped
          AND attname NOT IN ('org_id', 'workspace_id', 'compute_id', 'session_id', 'query_id', 'member_id')));
END
$grant$;

-- ingest_positions (section 3): the duplicate check's position, written in the batch's transaction under the
-- holder's organization; the final batch sets `final_at`, the interval close `member_ended_at`.
GRANT INSERT ON ingest_positions TO krishiv_platform_xorg;
GRANT UPDATE (position, updated_at, member_ended_at, final_at) ON ingest_positions TO krishiv_platform_xorg;

-- query_history. Row security is forced, so it binds the migration owner that runs the definer below (the owner has
-- no BYPASSRLS): these three policies let it reach the holder's rows only, with tenancy's expression; an unset
-- setting reaches none. No other role gets them.
CREATE POLICY owner_select ON query_history FOR SELECT TO krishiv_platform_owner
    USING (org_id = nullif(current_setting('krishiv.org_id', true), '')::uuid
           AND workspace_id = nullif(current_setting('krishiv.workspace_id', true), '')::uuid);
CREATE POLICY owner_delete ON query_history FOR DELETE TO krishiv_platform_owner
    USING (org_id = nullif(current_setting('krishiv.org_id', true), '')::uuid
           AND workspace_id = nullif(current_setting('krishiv.workspace_id', true), '')::uuid);
CREATE POLICY owner_insert ON query_history FOR INSERT TO krishiv_platform_owner
    WITH CHECK (org_id = nullif(current_setting('krishiv.org_id', true), '')::uuid
                AND workspace_id = nullif(current_setting('krishiv.workspace_id', true), '')::uuid);

-- Replaces one query_history row (section 4: the fill of a late Submitted, the engine end after the platform's) as a
-- DELETE and an INSERT, since no role updates a record: the new row has no position and the relay stamps it as any
-- insert (the export keeps the highest position per key). Finds the row by its key and `old_ended_at` (the live
-- row's); `new_row` holds content columns only (not the key or the relay's), a key outside them is refused with
-- 22023. Per column the new row is `coalesce(new, old)` when `prefer_new` (the engine's end) and `coalesce(old,
-- new)` otherwise (the fill: only columns still null); a JSON null is no value. The outcome columns `error_class`
-- and `cancel_reason` are the end's own: with `prefer_new` they come from the new row only, so an engine `Finished`
-- over the platform's `KRISHIV_COMPUTE_MEMBER_LOST` row has no error class (section 4: the engine end replaces the
-- platform's; review of 873ea094c). `tags` is merged by key, not replaced: the preferred row's value wins, except
-- `source`, where the old row's wins (the platform wrote it from the statement that ran the query; a client's tag of
-- that name must not replace it). Answers the replaced row's `state` (a state, not content: the engine end's writer
-- raises `query_live.state_seq` and sends `query.state` when it differs from the new one), and null when no row was
-- deleted (the caller counts `records_late_total`); never answers content. The caller holds the query's live row
-- (its upsert), so two rewrites of one key do not interleave.
CREATE FUNCTION query_history_rewrite(org uuid, workspace uuid, compute text, session text, query text,
                                      old_ended_at timestamptz, new_row jsonb, prefer_new boolean)
RETURNS text
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = pg_catalog, public, pg_temp
AS $fn$
DECLARE
    fixed constant text[] := ARRAY['org_id', 'workspace_id', 'compute_id', 'session_id', 'query_id',
                                   'insert_order', 'position', 'positioned_at'];
    content text[];
    old_row query_history;
    old_json jsonb;
    given jsonb;
    merged jsonb;
    bad text;
BEGIN
    IF org IS NULL OR workspace IS NULL OR compute IS NULL OR session IS NULL OR query IS NULL
       OR old_ended_at IS NULL OR prefer_new IS NULL OR new_row IS NULL OR jsonb_typeof(new_row) <> 'object' THEN
        RAISE EXCEPTION 'query_history_rewrite: the key, old_ended_at and prefer_new are set and new_row is an object'
            USING ERRCODE = 'invalid_parameter_value';
    END IF;
    SELECT array_agg(attname::text ORDER BY attnum) INTO content FROM pg_attribute
    WHERE attrelid = 'query_history'::regclass AND attnum > 0 AND NOT attisdropped AND attname <> ALL (fixed);
    SELECT k INTO bad FROM jsonb_object_keys(new_row) k WHERE k <> ALL (content) ORDER BY k LIMIT 1;
    IF bad IS NOT NULL THEN
        RAISE EXCEPTION 'query_history_rewrite: % is not a content column', bad
            USING ERRCODE = 'invalid_parameter_value';
    END IF;
    DELETE FROM query_history h
    WHERE h.org_id = org AND h.workspace_id = workspace AND h.compute_id = compute AND h.session_id = session
      AND h.query_id = query AND h.ended_at = old_ended_at
    RETURNING * INTO old_row;
    IF NOT FOUND THEN
        RETURN NULL;
    END IF;
    old_json := (SELECT coalesce(jsonb_object_agg(e.key, e.value), '{}'::jsonb)
                 FROM jsonb_each(to_jsonb(old_row)) e WHERE e.value <> 'null'::jsonb AND e.key <> ALL (fixed));
    given := (SELECT coalesce(jsonb_object_agg(e.key, e.value), '{}'::jsonb)
              FROM jsonb_each(new_row) e WHERE e.value <> 'null'::jsonb);
    merged := CASE WHEN prefer_new THEN (old_json - 'error_class' - 'cancel_reason') || given ELSE given || old_json END
              || jsonb_build_object('org_id', old_row.org_id, 'workspace_id', old_row.workspace_id,
                                    'compute_id', old_row.compute_id, 'session_id', old_row.session_id,
                                    'query_id', old_row.query_id);
    IF given ? 'tags' THEN
        merged := jsonb_set(merged, '{tags}',
                            CASE WHEN prefer_new THEN old_row.tags || (given -> 'tags')
                                 ELSE (given -> 'tags') || old_row.tags END
                            || CASE WHEN old_row.tags ? 'source'
                                    THEN jsonb_build_object('source', old_row.tags -> 'source')
                                    ELSE '{}'::jsonb END);
    END IF;
    EXECUTE format('INSERT INTO query_history (%1$s) SELECT %1$s FROM jsonb_populate_record(NULL::query_history, $1)',
                   (SELECT string_agg(quote_ident(c), ', ')
                    FROM unnest(ARRAY['org_id', 'workspace_id', 'compute_id', 'session_id', 'query_id']
                                || content) c))
        USING merged;
    RETURN old_row.state;
END
$fn$;
REVOKE EXECUTE ON FUNCTION query_history_rewrite(uuid, uuid, text, text, text, timestamptz, jsonb, boolean)
    FROM PUBLIC;
GRANT EXECUTE ON FUNCTION query_history_rewrite(uuid, uuid, text, text, text, timestamptz, jsonb, boolean)
    TO krishiv_platform_xorg;
