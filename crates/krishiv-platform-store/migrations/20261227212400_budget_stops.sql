-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
--
-- budget_stops: a budget may stop the running statements of its scope when it is used up. The evaluation of the
-- budgets writes `budget_stops`, a work of the computes reads it and cancels, and each statement it stops carries a
-- mark that becomes its reason, its audit record and the reason in the query history.

SET lock_timeout = '5s';

ALTER TABLE budgets
    ADD COLUMN on_exceeded text NOT NULL DEFAULT 'alert' CHECK (on_exceeded IN ('alert', 'cancel_queries')),
    ADD COLUMN include_jobs boolean NOT NULL DEFAULT false,
    ADD CONSTRAINT budgets_cancel_scope CHECK (on_exceeded = 'alert' OR dimension NOT LIKE 'tag:%'),
    ADD CONSTRAINT budgets_include_jobs CHECK (on_exceeded = 'cancel_queries' OR NOT include_jobs);

-- One row while a budget is over its amount in the month of now. It cancels only from `confirmed_at` until
-- `valid_until`, so an evaluation that no longer runs stops the cancels too. A transaction that needs a budget's row
-- and this one locks `budgets` first.
CREATE TABLE budget_stops (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    budget_id uuid NOT NULL,
    month date NOT NULL CHECK (extract(day FROM month) = 1),
    over_since timestamptz NOT NULL DEFAULT now(),
    confirmed_at timestamptz,
    valid_until timestamptz,
    -- In the budget's unit, as the last evaluation found it.
    spent bigint NOT NULL CHECK (spent >= 0),
    -- Of the budget when the row was written: a cancel compares them with the budget's of now.
    amount bigint NOT NULL,
    include_jobs boolean NOT NULL,
    dimension text NOT NULL CHECK (dimension IN ('workspace', 'compute', 'team')),
    value text NOT NULL,
    cancelled bigint NOT NULL DEFAULT 0 CHECK (cancelled >= 0),
    failed bigint NOT NULL DEFAULT 0 CHECK (failed >= 0),
    not_cancellable bigint NOT NULL DEFAULT 0 CHECK (not_cancellable >= 0),
    last_cancel_at timestamptz,
    leased_by uuid,
    leased_until timestamptz,
    PRIMARY KEY (org_id, workspace_id, budget_id),
    FOREIGN KEY (org_id, workspace_id, budget_id) REFERENCES budgets (org_id, workspace_id, id) ON DELETE CASCADE,
    CHECK ((confirmed_at IS NULL) = (valid_until IS NULL)),
    CHECK ((leased_by IS NULL) = (leased_until IS NULL))
);
-- The work `statements.budget_stop` finds the rows that cancel across organizations, by their keys alone.
SELECT tenancy_apply('budget_stops', 'workspace', 'org_id',
                     ARRAY['org_id', 'workspace_id', 'budget_id', 'confirmed_at', 'valid_until']);

ALTER TABLE console_statements
    ADD COLUMN cancel_reason text,
    -- The budget's id, its name then and the month.
    ADD COLUMN cancel_detail jsonb,
    ADD COLUMN cancel_marked_at timestamptz,
    ADD COLUMN cancel_recorded_at timestamptz,
    ADD COLUMN cancel_copied_at timestamptz,
    -- NOT VALID, so that the table is not read under this lock; 20261227212410 validates them.
    ADD CONSTRAINT console_statements_cancel_reason_check CHECK (cancel_reason IN ('budget')) NOT VALID,
    ADD CONSTRAINT console_statements_cancel_detail_check CHECK (jsonb_typeof(cancel_detail) = 'object') NOT VALID,
    ADD CONSTRAINT console_statements_cancel_mark
        CHECK (num_nonnulls(cancel_reason, cancel_detail, cancel_marked_at) IN (0, 3)) NOT VALID;

-- The marked statements whose audit record or history copy is still to be written; the record always comes first.
CREATE INDEX console_statements_cancel_due ON console_statements (finished_at)
    WHERE state = 'cancelled' AND cancel_marked_at IS NOT NULL AND cancel_copied_at IS NULL;

-- Many places end a statement, so the rule of when a mark becomes the reason is here: only a cancel within 10 minutes
-- of the mark was the budget's.
CREATE FUNCTION console_statements_cancel_mark()
RETURNS trigger
LANGUAGE plpgsql
SET search_path = pg_catalog, public, pg_temp
AS $fn$
BEGIN
    IF NEW.state <> 'cancelled' OR NEW.cancel_marked_at <= now() - interval '10 minutes' THEN
        NEW.cancel_reason := NULL;
        NEW.cancel_detail := NULL;
        NEW.cancel_marked_at := NULL;
    END IF;
    RETURN NEW;
END
$fn$;
REVOKE EXECUTE ON FUNCTION console_statements_cancel_mark() FROM PUBLIC;
CREATE TRIGGER console_statements_cancel_mark BEFORE UPDATE ON console_statements
    FOR EACH ROW WHEN (OLD.state IN ('pending', 'running') AND NEW.state NOT IN ('pending', 'running')
                       AND NEW.cancel_marked_at IS NOT NULL)
    EXECUTE FUNCTION console_statements_cancel_mark();

-- The search for marked statements, the sweep that empties a mark because it cancels for another cause, and the copy
-- to the history.
GRANT SELECT (cancel_marked_at, cancel_recorded_at, cancel_copied_at),
      UPDATE (cancel_reason, cancel_detail, cancel_marked_at, cancel_copied_at)
    ON console_statements TO krishiv_platform_xorg;

-- `query_history_rewrite()` of records_diagnoses, with one change: `budget` is the platform's own reason, so it
-- stays, or comes, whichever row is preferred, and only on a cancelled query.
CREATE OR REPLACE FUNCTION query_history_rewrite(org uuid, workspace uuid, compute text, session text, query text,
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
    new_ended_at timestamptz;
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
    IF merged ->> 'state' = 'cancelled'
       AND (old_row.cancel_reason = 'budget' OR new_row ->> 'cancel_reason' = 'budget') THEN
        merged := merged || '{"cancel_reason": "budget"}'::jsonb;
    ELSIF merged ->> 'cancel_reason' = 'budget' THEN
        merged := merged - 'cancel_reason';
    END IF;
    EXECUTE format('INSERT INTO query_history (%1$s) SELECT %1$s FROM jsonb_populate_record(NULL::query_history, $1) '
                   'RETURNING ended_at',
                   (SELECT string_agg(quote_ident(c), ', ')
                    FROM unnest(ARRAY['org_id', 'workspace_id', 'compute_id', 'session_id', 'query_id']
                                || content) c))
        INTO new_ended_at
        USING merged;
    INSERT INTO query_diagnoses_due (org_id, workspace_id, compute_id, session_id, query_id, ended_at, due_at)
    VALUES (old_row.org_id, old_row.workspace_id, old_row.compute_id, old_row.session_id, old_row.query_id,
            new_ended_at, greatest(new_ended_at + interval '2 minutes', now()));
    RETURN old_row.state;
END
$fn$;

-- A diagnosis may name a budget as its cause. The check is NOT VALID so that no partition is read under this lock;
-- 20261227212410 validates it.
ALTER TABLE query_diagnoses DROP CONSTRAINT query_diagnoses_cause_check;
ALTER TABLE query_diagnoses
    ADD CONSTRAINT query_diagnoses_cause_check CHECK (
        cause IN ('query_error', 'data_error', 'permission', 'not_found', 'out_of_memory', 'time_limit',
                  'cancelled_by_person', 'budget', 'compute_stopped', 'compute_lost', 'storage', 'network',
                  'platform_fault', 'engine_fault', 'unknown')) NOT VALID;
