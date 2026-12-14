-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv authors
-- T8 RT-2, K2.2 (PL3b): the queue of compute starts and the install's one admission row.
--
-- `compute_start_queue` has one entry per compute that waits for a start slot or holds one; `compute_admission` is
-- one row for the install: how many starts may run at once, and the number of the last admission. A slot in use is
-- an admitted entry still in the table, counted and never kept as a number, so a replica that dies leaks none.
--
-- Both tables are install-wide and no role has any privilege on them: a tenant must not read another tenant's
-- entries, and the bounds and the fair share need all of them. Every read and write is one of the definer functions
-- below. A caller acts only on a compute of the workspace its transaction is set to, and an answer never names
-- another tenant.
--
-- Lock order (the computes crate's `claims`): the claim row, the `computes` row, the admission row, then entries.
-- Each function that writes takes the admission row `FOR UPDATE` as its first statement, so no transaction ever
-- waits for an entry while it holds none. One write is outside this rule: the delete of a `computes` row (the purge of
-- a workspace) removes its entry through the foreign key. It never asks for the admission row, so it makes no
-- deadlock, but a function here may wait for that transaction to end.
--
-- Callers run in `READ COMMITTED`, and `compute_start_scope` refuses any other level: an older snapshot would miss an
-- entry that changed before the admission row was locked, without an error.
--
-- Times come from the caller's clock (`p_at`), as all times of decisions do.
SET lock_timeout = '5s';

CREATE TABLE compute_admission (
    one boolean PRIMARY KEY DEFAULT true CHECK (one),
    -- How many starts may run at once.
    slots integer NOT NULL DEFAULT 4 CHECK (slots >= 1),
    -- The number of the last admission; a share's `*_served` is the number of its own last one.
    served bigint NOT NULL DEFAULT 0 CHECK (served >= 0)
);
INSERT INTO compute_admission DEFAULT VALUES;

CREATE TABLE compute_start_queue (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    compute_id uuid NOT NULL,
    -- 1 restore (a compute that was running), 2 a person's start or a wake, 3 a scheduled job run, 4 a warm pool.
    class smallint NOT NULL CHECK (class BETWEEN 1 AND 4),
    -- Waiting, parked and ended are not stored: `compute_start_standing` reads them from the two times.
    state text NOT NULL DEFAULT 'queued' CHECK (state IN ('queued', 'admitted', 'displaced')),
    -- The order of arrival.
    place bigint GENERATED ALWAYS AS IDENTITY,
    -- Raised when a new request revives a dead entry; an operation that waits stores the turn it joined.
    turn bigint NOT NULL DEFAULT 1 CHECK (turn >= 1),
    -- After the deadline the entry takes no slot. A restore has none.
    deadline timestamptz,
    -- The end of a wake's grace: until then an entry past its deadline keeps its place.
    parked_until timestamptz,
    -- The number of the last admission of the entry's organization, and of its workspace: the share served least
    -- recently is next. Kept on the entries, so a share with no entry has no state; it comes back as if just served.
    org_served bigint NOT NULL,
    workspace_served bigint NOT NULL,
    queued_at timestamptz NOT NULL,
    admitted_at timestamptz,
    PRIMARY KEY (org_id, workspace_id, compute_id),
    FOREIGN KEY (org_id, workspace_id, compute_id) REFERENCES computes (org_id, workspace_id, id) ON DELETE CASCADE,
    CHECK ((class = 1) = (deadline IS NULL)),
    CHECK (class <> 1 OR parked_until IS NULL),
    CHECK ((state = 'admitted') = (admitted_at IS NOT NULL))
);

-- What an entry is now. The bounds count `waiting` and `parked` of classes 2 to 4, a slot is `admitted`, only those
-- counted in the bounds are displaced, and `displaced` and `ended` are dead: the compute's own pass removes them,
-- unless a new request revives them.
CREATE FUNCTION compute_start_standing(p_state text, p_deadline timestamptz, p_parked_until timestamptz,
                                       p_at timestamptz)
RETURNS text
LANGUAGE sql
IMMUTABLE
SET search_path = pg_catalog, public, pg_temp
AS $fn$
    SELECT CASE
        WHEN p_state IN ('admitted', 'displaced') THEN p_state
        WHEN p_deadline IS NULL OR p_deadline > p_at THEN 'waiting'
        WHEN p_parked_until > p_at THEN 'parked'
        ELSE 'ended'
    END
$fn$;
REVOKE EXECUTE ON FUNCTION compute_start_standing(text, timestamptz, timestamptz, timestamptz) FROM PUBLIC;

-- The waiting entries in the order they are admitted: by class, then round robin over the organizations, inside an
-- organization round robin over its workspaces, inside a workspace by arrival. A round begins with the share served
-- least recently.
CREATE FUNCTION compute_start_order(p_at timestamptz)
RETURNS TABLE (org_id uuid, workspace_id uuid, compute_id uuid, rank bigint)
LANGUAGE sql
STABLE
SET search_path = pg_catalog, public, pg_temp
AS $fn$
    WITH waiting AS (
        SELECT q.*, row_number() OVER (PARTITION BY q.class, q.org_id, q.workspace_id ORDER BY q.place) AS ws_round
        FROM public.compute_start_queue q
        WHERE public.compute_start_standing(q.state, q.deadline, q.parked_until, p_at) = 'waiting'
    ), rounds AS (
        SELECT w.*, row_number() OVER (PARTITION BY w.class, w.org_id
                                       ORDER BY w.ws_round, w.workspace_served, w.place) AS org_round
        FROM waiting w
    )
    SELECT r.org_id, r.workspace_id, r.compute_id,
           row_number() OVER (ORDER BY r.class, r.org_round, r.org_served, r.place)
    FROM rounds r
$fn$;
REVOKE EXECUTE ON FUNCTION compute_start_order(timestamptz) FROM PUBLIC;

-- The workspace the transaction is set to; none is refused, and so is a snapshot older than the admission lock.
CREATE FUNCTION compute_start_scope(OUT org uuid, OUT ws uuid)
LANGUAGE plpgsql
STABLE
SET search_path = pg_catalog, public, pg_temp
AS $fn$
BEGIN
    IF current_setting('transaction_isolation') <> 'read committed' THEN
        RAISE EXCEPTION 'the start queue is used in a READ COMMITTED transaction'
            USING ERRCODE = 'invalid_transaction_state';
    END IF;
    org := nullif(current_setting('krishiv.org_id', true), '')::uuid;
    ws := nullif(current_setting('krishiv.workspace_id', true), '')::uuid;
    IF org IS NULL OR ws IS NULL THEN
        RAISE EXCEPTION 'the start queue is used in a transaction of one workspace'
            USING ERRCODE = 'insufficient_privilege';
    END IF;
END
$fn$;
REVOKE EXECUTE ON FUNCTION compute_start_scope() FROM PUBLIC;

-- Queues a start of one compute: the body of `compute_start_enqueue` and `compute_start_restore`.
--
-- A live entry is shared: the request attaches to it, with the better class and the later times. With no entry, or a
-- dead one, the request is a new arrival: the workspace's and the organization's bounds first, then the install's. A
-- full install displaces the newest entry of the lowest class in the share furthest over its part when the arrival's
-- own share is under its part. The parts are equal, so the share furthest over is the one with the most entries.
--
-- `answer`: `queued`, `admitted` (it has a slot already), `over_share` (the arrival's own workspace or organization is
-- at its bound, or over its part of a full queue) or `degraded` (full, and neither is over its part). It depends on the
-- caller's own shares alone: how another organization's entries are spread is not told.
-- `turn`: the turn to wait on, null when refused. `ended_as`: why the turn before ended (`timeout`, `over_share`)
-- when this request revived the entry. `displaced`: another compute's entry was marked, so a loop has one to end.
CREATE FUNCTION compute_start_put(p_compute uuid, p_class smallint, p_deadline timestamptz,
                                  p_parked_until timestamptz, p_at timestamptz, p_max integer, p_max_org integer,
                                  p_max_workspace integer, OUT answer text, OUT turn bigint, OUT ended_as text,
                                  OUT displaced boolean)
LANGUAGE plpgsql
SET search_path = pg_catalog, public, pg_temp
AS $fn$
DECLARE
    s record;
    e public.compute_start_queue;
    standing text;
    last_served bigint;
    total bigint;
    orgs bigint;
    org_count bigint;
    workspaces bigint;
    ws_count bigint;
    org_part numeric;
    ws_part numeric;
    victim_org uuid;
    victim public.compute_start_queue;
BEGIN
    SELECT a.served INTO STRICT last_served FROM public.compute_admission a FOR UPDATE;
    SELECT * INTO s FROM public.compute_start_scope();
    displaced := false;
    IF p_at IS NULL THEN
        RAISE EXCEPTION 'a start is queued at a time' USING ERRCODE = 'invalid_parameter_value';
    END IF;
    IF p_deadline <= p_at THEN
        RAISE EXCEPTION 'the deadline of a start is not after its arrival' USING ERRCODE = 'invalid_parameter_value';
    END IF;

    SELECT q.* INTO e FROM public.compute_start_queue q
    WHERE q.org_id = s.org AND q.workspace_id = s.ws AND q.compute_id = p_compute;
    IF FOUND THEN
        standing := public.compute_start_standing(e.state, e.deadline, e.parked_until, p_at);
        IF standing = 'admitted' THEN
            answer := 'admitted';
            turn := e.turn;
            RETURN;
        ELSIF standing IN ('waiting', 'parked') THEN
            UPDATE public.compute_start_queue q
            SET class = least(q.class, p_class),
                -- `greatest` skips nulls, and a restore's missing deadline is the latest of all.
                deadline = CASE WHEN least(q.class, p_class) = 1 THEN NULL ELSE greatest(q.deadline, p_deadline) END,
                parked_until = CASE WHEN least(q.class, p_class) = 1 THEN NULL
                                    ELSE greatest(q.parked_until, p_parked_until) END
            WHERE q.org_id = s.org AND q.workspace_id = s.ws AND q.compute_id = p_compute;
            answer := 'queued';
            turn := e.turn;
            RETURN;
        END IF;
    END IF;

    -- A new arrival. A dead entry of its own is in none of the counts. A restore is never refused.
    IF p_class <> 1 THEN
        SELECT count(*), count(*) FILTER (WHERE c.org_id = s.org),
               count(*) FILTER (WHERE c.org_id = s.org AND c.workspace_id = s.ws),
               count(DISTINCT c.org_id) FILTER (WHERE c.org_id <> s.org) + 1,
               count(DISTINCT c.workspace_id) FILTER (WHERE c.org_id = s.org AND c.workspace_id <> s.ws) + 1
        INTO total, org_count, ws_count, orgs, workspaces
        FROM public.compute_start_queue c
        WHERE c.class <> 1
          AND public.compute_start_standing(c.state, c.deadline, c.parked_until, p_at) IN ('waiting', 'parked');
        IF ws_count >= p_max_workspace OR org_count >= p_max_org THEN
            answer := 'over_share';
            RETURN;
        END IF;
        IF total >= p_max THEN
            org_part := p_max::numeric / orgs;
            ws_part := org_part / workspaces;
            -- Under its organization's part: the largest organization gives a place. Else, under its workspace's part
            -- inside its own organization: that organization does.
            IF org_count < org_part THEN
                SELECT c.org_id INTO victim_org
                FROM public.compute_start_queue c
                WHERE c.class <> 1
                  AND public.compute_start_standing(c.state, c.deadline, c.parked_until, p_at)
                      IN ('waiting', 'parked')
                GROUP BY c.org_id HAVING count(*) > org_part
                ORDER BY count(*) DESC, max(c.place) DESC LIMIT 1;
            ELSIF ws_count < ws_part THEN
                victim_org := s.org;
            END IF;
            IF victim_org IS NOT NULL THEN
                SELECT v.* INTO victim
                FROM public.compute_start_queue v
                JOIN (SELECT c.workspace_id, count(*) AS n, max(c.place) AS newest
                      FROM public.compute_start_queue c
                      WHERE c.org_id = victim_org AND c.class <> 1
                        AND public.compute_start_standing(c.state, c.deadline, c.parked_until, p_at)
                            IN ('waiting', 'parked')
                      GROUP BY c.workspace_id ORDER BY n DESC, newest DESC LIMIT 1) w
                  ON w.workspace_id = v.workspace_id
                WHERE v.org_id = victim_org AND v.class <> 1
                  AND public.compute_start_standing(v.state, v.deadline, v.parked_until, p_at)
                      IN ('waiting', 'parked')
                ORDER BY v.class DESC, v.place DESC LIMIT 1;
            END IF;
            IF victim.compute_id IS NULL THEN
                -- Full, and the arrival may displace no one.
                answer := CASE WHEN org_count > org_part OR ws_count > ws_part THEN 'over_share' ELSE 'degraded' END;
                RETURN;
            END IF;
            UPDATE public.compute_start_queue q SET state = 'displaced'
            WHERE q.org_id = victim.org_id AND q.workspace_id = victim.workspace_id
              AND q.compute_id = victim.compute_id;
            displaced := true;
        END IF;
    END IF;

    IF e.compute_id IS NOT NULL THEN
        ended_as := CASE standing WHEN 'displaced' THEN 'over_share' ELSE 'timeout' END;
        -- The same row begins its next turn at the back; its share keeps its own last admission.
        UPDATE public.compute_start_queue q
        SET class = p_class, state = 'queued', place = DEFAULT, turn = q.turn + 1, deadline = p_deadline,
            parked_until = p_parked_until, queued_at = p_at
        WHERE q.org_id = s.org AND q.workspace_id = s.ws AND q.compute_id = p_compute
        RETURNING q.turn INTO turn;
    ELSE
        INSERT INTO public.compute_start_queue AS q
            (org_id, workspace_id, compute_id, class, deadline, parked_until, org_served, workspace_served, queued_at)
        SELECT s.org, s.ws, p_compute, p_class, p_deadline, p_parked_until,
               coalesce(max(o.org_served), last_served),
               coalesce(max(o.workspace_served) FILTER (WHERE o.workspace_id = s.ws), last_served), p_at
        FROM public.compute_start_queue o WHERE o.org_id = s.org
        RETURNING q.turn INTO turn;
    END IF;
    answer := 'queued';
END
$fn$;
REVOKE EXECUTE ON FUNCTION compute_start_put(uuid, smallint, timestamptz, timestamptz, timestamptz, integer, integer,
                                             integer) FROM PUBLIC;

-- The API's and the router's starts, in the transaction that asks the start. Class 1 is the reconcile loop's alone.
CREATE FUNCTION compute_start_enqueue(p_compute uuid, p_class smallint, p_deadline timestamptz,
                                      p_parked_until timestamptz, p_at timestamptz, p_max integer, p_max_org integer,
                                      p_max_workspace integer, OUT answer text, OUT turn bigint, OUT ended_as text,
                                      OUT displaced boolean)
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = pg_catalog, public, pg_temp
AS $fn$
BEGIN
    IF p_class IS NULL OR p_class NOT BETWEEN 2 AND 4 OR p_deadline IS NULL OR p_at IS NULL OR p_max IS NULL
       OR p_max_workspace IS NULL THEN
        RAISE EXCEPTION 'compute_start_enqueue: a class of 2 to 4, a deadline, a time and the bounds are needed'
            USING ERRCODE = 'invalid_parameter_value';
    END IF;
    SELECT p.answer, p.turn, p.ended_as, p.displaced INTO answer, turn, ended_as, displaced
    FROM public.compute_start_put(p_compute, p_class, p_deadline, p_parked_until, p_at, p_max, p_max_org,
                                  p_max_workspace) p;
END
$fn$;
REVOKE EXECUTE ON FUNCTION compute_start_enqueue(uuid, smallint, timestamptz, timestamptz, timestamptz, integer,
                                                 integer, integer) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION compute_start_enqueue(uuid, smallint, timestamptz, timestamptz, timestamptz, integer,
                                                integer, integer) TO krishiv_platform_app;

-- The reconcile loop's start of a compute that was running: ahead of every other class, no deadline, never refused.
CREATE FUNCTION compute_start_restore(p_compute uuid, p_at timestamptz, OUT answer text, OUT turn bigint,
                                      OUT ended_as text)
LANGUAGE sql
SECURITY DEFINER
SET search_path = pg_catalog, public, pg_temp
AS $fn$
    SELECT p.answer, p.turn, p.ended_as
    FROM public.compute_start_put(p_compute, 1::smallint, NULL, NULL, p_at, NULL, NULL, NULL) p
$fn$;
REVOKE EXECUTE ON FUNCTION compute_start_restore(uuid, timestamptz) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION compute_start_restore(uuid, timestamptz) TO krishiv_platform_xorg;

-- The compute's own pass, in its fenced write: admits the compute when it is among the first free slots, and answers
-- what its entry is after that with its turn (`none` and null without one).
CREATE FUNCTION compute_start_admit(p_compute uuid, p_at timestamptz, OUT standing text, OUT turn bigint)
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = pg_catalog, public, pg_temp
AS $fn$
DECLARE
    s record;
    free bigint;
    number bigint;
BEGIN
    -- Without a time every deadline would read as past.
    IF p_at IS NULL THEN
        RAISE EXCEPTION 'a start is admitted at a time' USING ERRCODE = 'invalid_parameter_value';
    END IF;
    SELECT a.slots, a.served + 1 INTO STRICT free, number FROM public.compute_admission a FOR UPDATE;
    SELECT * INTO s FROM public.compute_start_scope();
    SELECT public.compute_start_standing(q.state, q.deadline, q.parked_until, p_at), q.turn INTO standing, turn
    FROM public.compute_start_queue q
    WHERE q.org_id = s.org AND q.workspace_id = s.ws AND q.compute_id = p_compute;
    IF NOT FOUND THEN
        standing := 'none';
        RETURN;
    END IF;
    IF standing <> 'waiting' THEN
        RETURN;
    END IF;
    free := free - (SELECT count(*) FROM public.compute_start_queue q WHERE q.state = 'admitted');
    IF NOT EXISTS (SELECT 1 FROM public.compute_start_order(p_at) o
                   WHERE o.org_id = s.org AND o.workspace_id = s.ws AND o.compute_id = p_compute
                     AND o.rank <= free) THEN
        RETURN;
    END IF;
    -- Every admission is a turn of its share, a restore's too: it takes the same slot, so an organization whose
    -- computes are restored waits behind the others with its next start.
    UPDATE public.compute_admission SET served = number;
    UPDATE public.compute_start_queue q
    SET org_served = number,
        workspace_served = CASE WHEN q.workspace_id = s.ws THEN number ELSE q.workspace_served END,
        state = CASE WHEN q.workspace_id = s.ws AND q.compute_id = p_compute THEN 'admitted' ELSE q.state END,
        admitted_at = CASE WHEN q.workspace_id = s.ws AND q.compute_id = p_compute THEN p_at ELSE q.admitted_at END
    WHERE q.org_id = s.org;
    standing := 'admitted';
END
$fn$;
REVOKE EXECUTE ON FUNCTION compute_start_admit(uuid, timestamptz) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION compute_start_admit(uuid, timestamptz) TO krishiv_platform_xorg;

-- Removes the compute's entry, with its slot, in the fenced write that records how its start ended. Only the turn the
-- pass read: a request that revived the entry since then keeps it. Answers whether an entry went.
CREATE FUNCTION compute_start_release(p_compute uuid, p_turn bigint)
RETURNS boolean
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = pg_catalog, public, pg_temp
AS $fn$
DECLARE
    s record;
BEGIN
    PERFORM 1 FROM public.compute_admission a FOR UPDATE;
    SELECT * INTO s FROM public.compute_start_scope();
    DELETE FROM public.compute_start_queue q
    WHERE q.org_id = s.org AND q.workspace_id = s.ws AND q.compute_id = p_compute AND q.turn = p_turn;
    RETURN FOUND;
END
$fn$;
REVOKE EXECUTE ON FUNCTION compute_start_release(uuid, bigint) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION compute_start_release(uuid, bigint) TO krishiv_platform_xorg;

-- The computes whose next pass has something to do here: a slot is free for them, or their entry is dead. A loop makes
-- each due in a transaction of its own after a slot is freed or an entry displaced. It takes no lock: the pass
-- decides. Like the cross-organization role's reads, it answers only with no holder set.
CREATE FUNCTION compute_start_next(p_at timestamptz)
RETURNS TABLE (org_id uuid, workspace_id uuid, compute_id uuid)
LANGUAGE sql
STABLE
SECURITY DEFINER
SET search_path = pg_catalog, public, pg_temp
AS $fn$
    SELECT n.org_id, n.workspace_id, n.compute_id
    FROM (
        SELECT o.org_id, o.workspace_id, o.compute_id, o.rank
        FROM public.compute_start_order(p_at) o
        WHERE o.rank <= (SELECT a.slots FROM public.compute_admission a)
                        - (SELECT count(*) FROM public.compute_start_queue q WHERE q.state = 'admitted')
        UNION ALL
        SELECT q.org_id, q.workspace_id, q.compute_id, 0
        FROM public.compute_start_queue q
        WHERE public.compute_start_standing(q.state, q.deadline, q.parked_until, p_at) IN ('displaced', 'ended')
    ) n
    WHERE nullif(current_setting('krishiv.org_id', true), '') IS NULL
    ORDER BY n.rank
$fn$;
REVOKE EXECUTE ON FUNCTION compute_start_next(timestamptz) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION compute_start_next(timestamptz) TO krishiv_platform_xorg;
