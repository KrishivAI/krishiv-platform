-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv authors
-- `design/platform-specs/computes.md` section 6.2 and `router.md` section 5.1 (T8 K2.2): a slow start lowers the limit on
-- starts at once only when another compute held a slot during it, and a wake that comes back to its place in the
-- queue is known as the same wake.
SET lock_timeout = '5s';

-- A start that ran alone says nothing about how many the backend takes at once: on a host where every start is slow, the
-- limit would go to the smallest and stay there. An admitted entry learns of another one when that one leaves
-- (`compute_start_release`) and, for those still there, when its own start ends (`compute_start_sample`).
ALTER TABLE compute_start_queue ADD COLUMN shared boolean NOT NULL DEFAULT false;

CREATE OR REPLACE FUNCTION compute_start_release(p_compute uuid, p_turn bigint)
RETURNS boolean
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = pg_catalog, public, pg_temp
AS $fn$
DECLARE
    s record;
    was text;
BEGIN
    PERFORM 1 FROM public.compute_admission a FOR UPDATE;
    SELECT * INTO s FROM public.compute_start_scope();
    DELETE FROM public.compute_start_queue q
    WHERE q.org_id = s.org AND q.workspace_id = s.ws AND q.compute_id = p_compute AND q.turn = p_turn
    RETURNING q.state INTO was;
    IF was = 'admitted' THEN
        UPDATE public.compute_start_queue q SET shared = true WHERE q.state = 'admitted' AND NOT q.shared;
    END IF;
    RETURN was IS NOT NULL;
END
$fn$;

-- What one start that the backend accepted at `p_started` says when it ended, running or by the start timeout: it was
-- slow or not. In the fenced write that records it, before its slot is released. A compute with no slot gives no
-- sample. A decrease forgets the slow starts before it, so the next one needs two computes again.
CREATE OR REPLACE FUNCTION compute_start_sample(p_compute uuid, p_slow boolean, p_started timestamptz, p_at timestamptz)
RETURNS void
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = pg_catalog, public, pg_temp
AS $fn$
DECLARE
    a record;
    s record;
    used bigint;
    held boolean;
    beside boolean;
BEGIN
    IF p_slow IS NULL OR p_started IS NULL OR p_at IS NULL THEN
        RAISE EXCEPTION 'a start is slow or not, and has its times' USING ERRCODE = 'invalid_parameter_value';
    END IF;
    SELECT * INTO STRICT a FROM public.compute_admission FOR UPDATE;
    SELECT * INTO s FROM public.compute_start_scope();
    SELECT count(*), coalesce(bool_or(q.mine), false), count(*) > 1 OR coalesce(bool_or(q.mine AND q.shared), false)
    INTO used, held, beside
    FROM (SELECT c.shared, c.org_id = s.org AND c.workspace_id = s.ws AND c.compute_id = p_compute AS mine
          FROM public.compute_start_queue c WHERE c.state = 'admitted') q;
    IF NOT held OR (p_started < a.decreased_at AND public.compute_start_recent(a.decreased_at, p_at)) THEN
        RETURN;
    END IF;
    IF NOT p_slow THEN
        IF used * 2 < a.slots THEN
            RETURN;
        END IF;
        UPDATE public.compute_admission
        SET slots = CASE WHEN a.fast + 1 >= a.slots THEN least(a.slots + 1, a.slots_max) ELSE a.slots END,
            fast = CASE WHEN a.fast + 1 >= a.slots THEN 0 ELSE a.fast + 1 END;
    ELSIF NOT beside THEN
        RETURN;
    ELSIF a.slow_compute <> p_compute AND public.compute_start_recent(a.slow_at, p_at) THEN
        UPDATE public.compute_admission
        SET slots = greatest(a.slots / 2, a.slots_min), fast = 0, slow_at = p_at, slow_compute = NULL,
            decreased_at = p_at;
    ELSE
        UPDATE public.compute_admission SET slow_at = p_at, slow_compute = p_compute;
    END IF;
END
$fn$;

-- Whether an earlier wake has a place in the queue of starts for the caller's own compute: it waits, is parked or holds a
-- slot. Such a wake is the same one (the router's hold ended and its client came back). Takes no lock: a place lost
-- right after is asked again without a count.
CREATE FUNCTION compute_start_woken(p_compute uuid, p_at timestamptz)
RETURNS boolean
LANGUAGE plpgsql
STABLE
SECURITY DEFINER
SET search_path = pg_catalog, public, pg_temp
AS $fn$
DECLARE
    s record;
BEGIN
    IF p_at IS NULL THEN
        RAISE EXCEPTION 'a wake has a place at a time' USING ERRCODE = 'invalid_parameter_value';
    END IF;
    SELECT * INTO s FROM public.compute_start_scope();
    -- Only a wake sets `parked_until`.
    RETURN EXISTS (SELECT 1 FROM public.compute_start_queue q
                   WHERE q.org_id = s.org AND q.workspace_id = s.ws AND q.compute_id = p_compute
                     AND q.parked_until IS NOT NULL
                     AND public.compute_start_standing(q.state, q.deadline, q.parked_until, p_at)
                         IN ('waiting', 'parked', 'admitted'));
END
$fn$;
REVOKE EXECUTE ON FUNCTION compute_start_woken(uuid, timestamptz) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION compute_start_woken(uuid, timestamptz) TO krishiv_platform_app;
