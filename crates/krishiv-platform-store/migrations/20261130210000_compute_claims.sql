-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv authors
-- CM-T4 (CM-B): the reconcile loop's claim row and its writes.
--
-- `compute_claims` is the TA1.15 queue's row for one compute: one per compute, inserted with it by the application
-- role (the API's create), removed with it. A pass claims a row whose lease is free or lapsed and that is due,
-- raising `lease_epoch` by one; every write of the pass is made in a transaction whose first statement locks the
-- row and checks `lease_owner` and `lease_epoch` (section 6.1 step 3), so a holder that stalled past its lease
-- writes nothing. `due_at` is when the next pass should run: the start paths set it to now (and notify), a pass
-- that ends sets it from what it waits for (the 10 s timer at most).
--
-- The loop runs as the cross-organization role (rule 1.1.3): with no holder set it reads every organization's
-- claims and writes nothing; it claims and writes one compute at a time under that compute's settings, through the
-- tables' `tenancy` policies. Its write grants are the lines below, each an entry of the testkit catalog check's
-- `XORG_GRANTS`.
SET lock_timeout = '5s';

CREATE TABLE compute_claims (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    compute_id uuid NOT NULL,
    due_at timestamptz NOT NULL DEFAULT now(),
    lease_owner uuid,
    lease_until timestamptz,
    lease_epoch bigint NOT NULL DEFAULT 0 CHECK (lease_epoch >= 0),
    -- The cause of the start a start path asked (section 6.2: `start`, `wake`, `statement`, `scheduled`,
    -- `restart`), written with `desired_state = running`; the pass that inserts the member copies it into the
    -- member's `start_cause` and clears it in the same transaction.
    start_cause text CHECK (start_cause IN ('restart', 'scheduled', 'start', 'wake', 'statement')),
    PRIMARY KEY (org_id, workspace_id, compute_id),
    FOREIGN KEY (org_id, workspace_id, compute_id) REFERENCES computes (org_id, workspace_id, id) ON DELETE CASCADE,
    CHECK ((lease_owner IS NULL) = (lease_until IS NULL))
);
CREATE INDEX compute_claims_due ON compute_claims (due_at);
SELECT tenancy_apply('compute_claims', 'workspace');

-- The reconcile loop (section 6.1): the claim's lease columns, and the asked cause it takes.
GRANT UPDATE (due_at, lease_owner, lease_until, lease_epoch, start_cause) ON compute_claims TO krishiv_platform_xorg;
-- The loop's member rows (sections 3, 6.1, 6.5): a new member is inserted `pending` before the backend is asked;
-- its state, the backend's answers and observations are updated in the fenced transaction.
GRANT INSERT ON compute_members TO krishiv_platform_xorg;
GRANT UPDATE (state, state_reason, address, engine_version, backend_ref, accepts_new, started_at, ready_at,
              last_seen_at, client_endpoints, generation, updated_at) ON compute_members TO krishiv_platform_xorg;
-- The billing record (section 9): opened and closed in the member's fenced transaction.
GRANT INSERT ON compute_intervals TO krishiv_platform_xorg;
GRANT UPDATE (stopped_at, stop_reason, updated_at) ON compute_intervals TO krishiv_platform_xorg;
-- The compute's events (section 13).
GRANT INSERT ON compute_events TO krishiv_platform_xorg;
-- The compute row's loop-written columns: a crash loop's or a certificate's stop (sections 3.1, 6.5) and the
-- `start_refusal` projection beside it.
GRANT UPDATE (desired_state, stop_reason, start_refusal, generation, updated_at) ON computes
    TO krishiv_platform_xorg;
-- The router table's version (`router.md` section 4.2): a member that becomes or stops being an address.
GRANT SELECT, UPDATE (v) ON router_table_version TO krishiv_platform_xorg;
