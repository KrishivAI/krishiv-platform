-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv authors
-- RT-T2: guard 2 of wake on connect at the manager.
--
-- One row per wake the manager tried, with the router's source address and its outcome `started` (true: the start
-- was made; false: the start gate refused it).
-- Each router copy counts in memory; this table is the count over all copies and all manager replicas: at most
-- 20 wakes per compute per hour from all sources and 3 per source address per compute per 10 minutes, else the
-- route answers 429. The route counts, inserts and starts in one transaction under the compute's claim row lock
-- (the lock order of the computes crate's `claims`), so two replicas never both take the last wake and a failed
-- call counts nothing. A row with `started` younger than the route's 30 s window makes a call from any replica the
-- same wake (no new row); a refusal is not remembered (section 5.1), so the next call runs the gate again and
-- counts a row of its own. Rows older than the hour go with the compute's next count and with the housekeeping work
-- `computes.wakes` (every 10 minutes), and with the compute: a compute keeps at most 20 rows, none past about
-- 70 minutes.
SET lock_timeout = '5s';

CREATE TABLE compute_wakes (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    id uuid NOT NULL,
    compute_id uuid NOT NULL,
    source_addr inet NOT NULL,
    started boolean NOT NULL,
    at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (org_id, workspace_id, id),
    FOREIGN KEY (org_id, workspace_id) REFERENCES workspaces (org_id, id),
    FOREIGN KEY (org_id, workspace_id, compute_id) REFERENCES computes (org_id, workspace_id, id) ON DELETE CASCADE
);
CREATE INDEX compute_wakes_compute ON compute_wakes (org_id, workspace_id, compute_id, at);
-- The housekeeping work's search over all organizations.
CREATE INDEX compute_wakes_at ON compute_wakes (at);
SELECT tenancy_apply('compute_wakes', 'workspace');
