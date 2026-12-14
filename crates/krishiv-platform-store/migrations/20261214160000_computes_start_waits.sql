-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv authors
-- `design/platform-specs/computes.md` section 6.2 (T8 K2.2): whether the entry of the caller's own compute waits for a
-- slot or holds one, so the wake route repeats a remembered answer only then. The queue stays closed to every role.
SET lock_timeout = '5s';

-- A displaced, ended or parked entry needs a new request. Takes no lock: an entry that dies right after is found by the
-- next call.
CREATE FUNCTION compute_start_waits(p_compute uuid, p_at timestamptz)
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
        RAISE EXCEPTION 'a start waits at a time' USING ERRCODE = 'invalid_parameter_value';
    END IF;
    SELECT * INTO s FROM public.compute_start_scope();
    RETURN EXISTS (SELECT 1 FROM public.compute_start_queue q
                   WHERE q.org_id = s.org AND q.workspace_id = s.ws AND q.compute_id = p_compute
                     AND public.compute_start_standing(q.state, q.deadline, q.parked_until, p_at)
                         IN ('waiting', 'admitted'));
END
$fn$;
REVOKE EXECUTE ON FUNCTION compute_start_waits(uuid, timestamptz) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION compute_start_waits(uuid, timestamptz) TO krishiv_platform_app;
