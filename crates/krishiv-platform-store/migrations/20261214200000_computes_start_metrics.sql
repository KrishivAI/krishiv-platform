-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv authors
-- `design/platform-specs/computes.md` sections 6.2 and 13 (T8 K2.2): what the metrics of the queue of starts read.
SET lock_timeout = '5s';

-- The limit on starts at once and the starts that wait, parked ones among them, over the whole install. Takes no lock.
-- Like the cross-organization role's reads, it answers only with no holder set.
CREATE FUNCTION compute_start_counts(p_at timestamptz, OUT slots integer, OUT queued bigint)
LANGUAGE plpgsql
STABLE
SECURITY DEFINER
SET search_path = pg_catalog, public, pg_temp
AS $fn$
BEGIN
    IF p_at IS NULL THEN
        RAISE EXCEPTION 'starts wait at a time' USING ERRCODE = 'invalid_parameter_value';
    END IF;
    IF nullif(current_setting('krishiv.org_id', true), '') IS NOT NULL THEN
        RAISE EXCEPTION 'the counts of the start queue are the install''s' USING ERRCODE = 'insufficient_privilege';
    END IF;
    SELECT a.slots INTO STRICT slots FROM public.compute_admission a;
    SELECT count(*) INTO queued FROM public.compute_start_queue q
    WHERE public.compute_start_standing(q.state, q.deadline, q.parked_until, p_at) IN ('waiting', 'parked');
END
$fn$;
REVOKE EXECUTE ON FUNCTION compute_start_counts(timestamptz) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION compute_start_counts(timestamptz) TO krishiv_platform_xorg;

-- The class of the caller's own compute and since when it waited, when it got its slot at `p_at`, the time this
-- transaction gave `compute_start_admit`; no row for a slot it had before.
CREATE FUNCTION compute_start_waited(p_compute uuid, p_at timestamptz)
RETURNS TABLE (class smallint, queued_at timestamptz)
LANGUAGE plpgsql
STABLE
SECURITY DEFINER
SET search_path = pg_catalog, public, pg_temp
AS $fn$
DECLARE
    s record;
BEGIN
    SELECT * INTO s FROM public.compute_start_scope();
    RETURN QUERY SELECT q.class, q.queued_at FROM public.compute_start_queue q
    WHERE q.org_id = s.org AND q.workspace_id = s.ws AND q.compute_id = p_compute AND q.admitted_at = p_at;
END
$fn$;
REVOKE EXECUTE ON FUNCTION compute_start_waited(uuid, timestamptz) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION compute_start_waited(uuid, timestamptz) TO krishiv_platform_xorg;
