-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
-- The organization's quotas (`tenancy.md` section 5, PL6, PL7) and the vCPUs running at once that the start of a
-- compute is checked against. A missing row or a null limit is no limit.
SET lock_timeout = '5s';

CREATE TABLE org_quotas (
    org_id uuid NOT NULL,
    id uuid NOT NULL,
    quota text NOT NULL CHECK (quota <> ''),
    -- Both null: the organization's own quota.
    holder_kind text CHECK (holder_kind <> ''),
    holder_id uuid,
    -- Null: the limit was removed. The row stays, so that its version never starts again (the `ETag`).
    limit_value bigint CHECK (limit_value >= 0),
    unit text NOT NULL CHECK (unit <> ''),
    version bigint NOT NULL DEFAULT 1 CHECK (version > 0),
    CHECK ((holder_kind IS NULL) = (holder_id IS NULL)),
    PRIMARY KEY (org_id, id),
    UNIQUE NULLS NOT DISTINCT (org_id, quota, holder_kind, holder_id),
    FOREIGN KEY (org_id) REFERENCES organizations (id) ON DELETE CASCADE
);
SELECT tenancy_apply('org_quotas', 'organization', xorg_select => ARRAY['org_id', 'id']);

-- The vCPUs of each size of the install. Seeded with the shipped size list; a settings file with its own sizes
-- writes them here. A size is never removed: computes may still carry it.
CREATE TABLE compute_size_vcpus (
    name text PRIMARY KEY,
    vcpus integer NOT NULL CHECK (vcpus > 0)
);
INSERT INTO compute_size_vcpus (name, vcpus) VALUES ('XS', 4), ('S', 8), ('M', 16), ('L', 32), ('XL', 64);
GRANT SELECT ON compute_size_vcpus TO krishiv_platform_app;

-- A start sees its own workspace's computes only; the organization's limit counts every workspace's. The function
-- returns one sum, of the organization of the caller's transaction.
CREATE POLICY owner_read ON computes FOR SELECT TO krishiv_platform_owner USING (true);

CREATE FUNCTION org_running_vcpus(leave_out uuid)
RETURNS bigint
LANGUAGE sql
STABLE
SECURITY DEFINER
SET search_path = pg_catalog, public, pg_temp
AS $fn$
    -- A size the table lacks counts as the largest integer: with a limit set, nothing more starts.
    SELECT coalesce(sum(coalesce(s.vcpus, 2147483647)), 0)::bigint
    FROM computes c LEFT JOIN compute_size_vcpus s ON s.name = c.size
    WHERE c.org_id = nullif(current_setting('krishiv.org_id', true), '')::uuid
      AND c.deleted_at IS NULL AND c.backend <> 'registered' AND c.id IS DISTINCT FROM leave_out
      -- Running, or starting: a queued start keeps `desired_state = stopped` until it is admitted.
      -- A stop sets a reason and may leave the entry for the loop to remove.
      AND (c.desired_state = 'running' OR c.stop_reason IS NULL AND EXISTS (
          SELECT 1 FROM compute_start_queue q
          WHERE q.org_id = c.org_id AND q.workspace_id = c.workspace_id AND q.compute_id = c.id
            AND compute_start_standing(q.state, q.deadline, q.parked_until, now())
                IN ('waiting', 'parked', 'admitted')))
$fn$;
REVOKE EXECUTE ON FUNCTION org_running_vcpus(uuid) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION org_running_vcpus(uuid) TO krishiv_platform_app;
