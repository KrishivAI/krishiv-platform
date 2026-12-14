-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv authors
-- `design/platform-specs/computes.md` section 6.2 (T8 K2.2): the install's limit on starts at once follows how long the
-- backend takes for a start (additive increase, multiplicative decrease). `compute_admission.slots` is the limit now;
-- the columns below are its bounds, which `platformd` writes at start, and what the last starts said.
--
-- The rule: a start that took longer than its target is slow. One slow compute says nothing about the backend, so the
-- limit is halved at a slow start only when another compute's was slow within the 10 minutes before. A start accepted
-- before the last decrease is not counted, so one slow spell cuts once. The limit grows by one after as many fast
-- starts as there are slots, and only starts that found half of the slots in use count: a limit that nothing
-- tries says nothing. Below its initial value with no slow start for 10 minutes, it goes back to that value.
SET lock_timeout = '5s';

ALTER TABLE compute_admission
    ADD COLUMN slots_min integer NOT NULL DEFAULT 1 CHECK (slots_min >= 1),
    ADD COLUMN slots_initial integer NOT NULL DEFAULT 4,
    ADD COLUMN slots_max integer NOT NULL DEFAULT 32,
    -- Fast starts since the limit last changed.
    ADD COLUMN fast integer NOT NULL DEFAULT 0 CHECK (fast >= 0),
    -- The last slow start, and its compute until a decrease has used it.
    ADD COLUMN slow_at timestamptz,
    ADD COLUMN slow_compute uuid,
    ADD COLUMN decreased_at timestamptz,
    ADD CHECK (slots_initial BETWEEN slots_min AND slots_max),
    ADD CHECK (slots BETWEEN slots_min AND slots_max);

-- Whether `p_then` is within 10 minutes of `p_at`, on either side: a time that a clock ahead of the others wrote holds
-- the limit no longer than a right one.
CREATE FUNCTION compute_start_recent(p_then timestamptz, p_at timestamptz)
RETURNS boolean
LANGUAGE sql
IMMUTABLE
SET search_path = pg_catalog, public, pg_temp
AS $fn$
    SELECT coalesce(p_then > p_at - interval '600 seconds' AND p_then < p_at + interval '600 seconds', false)
$fn$;
REVOKE EXECUTE ON FUNCTION compute_start_recent(timestamptz, timestamptz) FROM PUBLIC;

-- The bounds from the settings file, at `platformd`'s start. A limit that still has its initial value follows a new
-- one; any other is only brought into the bounds. Answers only with no holder set: no tenant's work calls it.
CREATE FUNCTION compute_start_limits(p_min integer, p_initial integer, p_max integer)
RETURNS void
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = pg_catalog, public, pg_temp
AS $fn$
BEGIN
    IF nullif(current_setting('krishiv.org_id', true), '') IS NOT NULL THEN
        RAISE EXCEPTION 'the start limits are the install''s' USING ERRCODE = 'insufficient_privilege';
    END IF;
    UPDATE public.compute_admission a
    SET slots = CASE WHEN a.slots = a.slots_initial THEN p_initial ELSE least(greatest(a.slots, p_min), p_max) END,
        slots_min = p_min, slots_initial = p_initial, slots_max = p_max
    WHERE (a.slots_min, a.slots_initial, a.slots_max) IS DISTINCT FROM (p_min, p_initial, p_max);
END
$fn$;
REVOKE EXECUTE ON FUNCTION compute_start_limits(integer, integer, integer) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION compute_start_limits(integer, integer, integer) TO krishiv_platform_xorg;

-- Before an admission: brings a limit that was cut back to its initial value once the slow spell is over. The admission
-- row is locked only when it changes; the condition is read again under the lock.
CREATE FUNCTION compute_start_recover(p_at timestamptz)
RETURNS void
LANGUAGE sql
SECURITY DEFINER
SET search_path = pg_catalog, public, pg_temp
AS $fn$
    UPDATE public.compute_admission a
    SET slots = a.slots_initial, fast = 0
    WHERE p_at IS NOT NULL AND a.slots < a.slots_initial AND NOT public.compute_start_recent(a.slow_at, p_at)
$fn$;
REVOKE EXECUTE ON FUNCTION compute_start_recover(timestamptz) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION compute_start_recover(timestamptz) TO krishiv_platform_xorg;

-- What one start that reached `running` says: the backend accepted it at `p_started`, and it was slow or not. In the
-- fenced write that records it, before its slot is released. A compute with no slot gives no sample.
CREATE FUNCTION compute_start_sample(p_compute uuid, p_slow boolean, p_started timestamptz, p_at timestamptz)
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
BEGIN
    IF p_slow IS NULL OR p_started IS NULL OR p_at IS NULL THEN
        RAISE EXCEPTION 'a start is slow or not, and has its times' USING ERRCODE = 'invalid_parameter_value';
    END IF;
    SELECT * INTO STRICT a FROM public.compute_admission FOR UPDATE;
    SELECT * INTO s FROM public.compute_start_scope();
    SELECT count(*), coalesce(bool_or(q.org_id = s.org AND q.workspace_id = s.ws AND q.compute_id = p_compute), false)
    INTO used, held
    FROM public.compute_start_queue q
    WHERE q.state = 'admitted';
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
    ELSIF a.slow_compute <> p_compute AND public.compute_start_recent(a.slow_at, p_at) THEN
        UPDATE public.compute_admission
        SET slots = greatest(a.slots / 2, a.slots_min), fast = 0, slow_at = p_at, slow_compute = NULL,
            decreased_at = p_at;
    ELSE
        UPDATE public.compute_admission SET slow_at = p_at, slow_compute = p_compute;
    END IF;
END
$fn$;
REVOKE EXECUTE ON FUNCTION compute_start_sample(uuid, boolean, timestamptz, timestamptz) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION compute_start_sample(uuid, boolean, timestamptz, timestamptz) TO krishiv_platform_xorg;
