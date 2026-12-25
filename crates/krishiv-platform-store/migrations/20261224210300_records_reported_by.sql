-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
--
-- records_reported_by: a query's record says who reported it. `platform`: a member the platform runs. `compute`: a
-- registered compute's own delivery, which is its owner's word: such a row names no person, job or space, and its
-- tags stand in `claimed_tags`, which no cost read takes for a cost tag.

SET lock_timeout = '5s';

ALTER TABLE query_live
    ADD COLUMN reported_by text NOT NULL DEFAULT 'platform' CHECK (reported_by IN ('platform', 'compute')),
    ADD COLUMN claimed_tags jsonb;

-- A constant default rewrites no partition. The check is NOT VALID so that no partition is read under this lock
-- either: each row there has the default, and every new row is checked.
ALTER TABLE query_history
    ADD COLUMN reported_by text NOT NULL DEFAULT 'platform',
    ADD COLUMN claimed_tags jsonb;
ALTER TABLE query_history
    ADD CONSTRAINT query_history_reported_by_check CHECK (reported_by IN ('platform', 'compute')) NOT VALID;

-- The older grants listed the columns of their day. History has no UPDATE for any role: a changed row is a DELETE and
-- an INSERT. `updated_at` is read by the sweep of a compute's live rows that never ended.
GRANT INSERT (reported_by, claimed_tags) ON query_history TO krishiv_platform_app, krishiv_platform_xorg;
GRANT SELECT (reported_by, updated_at), INSERT (reported_by, claimed_tags), UPDATE (reported_by, claimed_tags)
    ON query_live TO krishiv_platform_xorg;

-- The count of a compute's live rows and the sweep of those that never ended.
CREATE INDEX query_live_reported ON query_live (org_id, workspace_id, compute_id)
    WHERE reported_by = 'compute' AND state <> 'ended';

-- `query_history_end()` of records_diagnoses, with one change: the end keeps who reported the query and its claimed
-- tags from the live row.
CREATE OR REPLACE FUNCTION query_history_end(org uuid, workspace uuid, compute text, session text, query text,
                                             new_row jsonb)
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
                                       'space_id', 'reported_by', 'claimed_tags'];
    content text[];
    live jsonb;
    given jsonb;
    merged jsonb;
    bad text;
    new_state text;
    new_ended_at timestamptz;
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
    EXECUTE format('INSERT INTO query_history (%1$s) SELECT %1$s FROM jsonb_populate_record(NULL::query_history, $1) '
                   'RETURNING state, ended_at',
                   (SELECT string_agg(quote_ident(c), ', ')
                    FROM unnest(ARRAY['org_id', 'workspace_id', 'compute_id', 'session_id', 'query_id']
                                || content) c
                    WHERE merged ? c))
        INTO new_state, new_ended_at
        USING merged;
    IF new_state IN ('failed', 'cancelled') THEN
        INSERT INTO query_diagnoses_due (org_id, workspace_id, compute_id, session_id, query_id, ended_at, due_at)
        VALUES (org, workspace, compute, session, query, new_ended_at,
                greatest(new_ended_at + interval '2 minutes', now()));
    END IF;
    RETURN true;
END
$fn$;

-- A claim is never charged, so a late one owes no correction. Otherwise the trigger is that of `records_usage_late`.
DROP TRIGGER usage_late_record ON query_history;
CREATE TRIGGER usage_late_record AFTER INSERT ON query_history
    FOR EACH ROW WHEN (NEW.reported_by = 'platform' AND NEW.started_at < NEW.ended_at
                       AND NEW.started_at < now() - interval '2 hours')
    EXECUTE FUNCTION usage_late_record();
