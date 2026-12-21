-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
--
-- cost_budgets: a workspace's budgets and the alerts each
-- one has used up. A budget only alerts; it stops nothing.

SET lock_timeout = '5s';

CREATE TABLE budgets (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    id uuid NOT NULL,
    name text NOT NULL CHECK (name <> ''),
    -- What it counts, as `usage_day_sums` names it. Fixed with the unit at create: a moved budget would stay silent.
    dimension text NOT NULL CHECK (dimension IN ('workspace', 'compute', 'team', 'job') OR dimension LIKE 'tag:_%'),
    value text NOT NULL CHECK ((dimension = 'workspace') = (value = '')),
    unit text NOT NULL CHECK (unit IN ('core_hours', 'cost')),
    -- For a calendar month in UTC: whole core-hours, or the smallest unit of the operator's currency. With the limit
    -- an amount times the microseconds of an hour fits in 64 bits.
    amount bigint NOT NULL CHECK (amount BETWEEN 1 AND 5000000000),
    -- Percentages.
    thresholds integer[] NOT NULL CHECK (cardinality(thresholds) BETWEEN 1 AND 5
                                         AND 1 <= ALL (thresholds) AND 1000 >= ALL (thresholds)
                                         AND array_position(thresholds, NULL) IS NULL),
    forecast boolean NOT NULL,
    anomaly boolean NOT NULL,
    destination_ids uuid[] NOT NULL DEFAULT '{}',
    -- The number of its last event in the outbox, raised under the row's lock.
    event_seq bigint NOT NULL DEFAULT 0 CHECK (event_seq >= 0),
    created_by uuid NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    version bigint NOT NULL DEFAULT 1,
    PRIMARY KEY (org_id, workspace_id, id),
    UNIQUE (org_id, workspace_id, name),
    FOREIGN KEY (org_id, workspace_id) REFERENCES workspaces (org_id, id)
);
-- The job `cost.budget_evaluate` finds the budgets across organizations; it reads no name and no amount there.
SELECT tenancy_apply('budgets', 'workspace', 'org_id', ARRAY['org_id', 'workspace_id', 'id']);

-- An alert is used up for its month: the key lets two replicas record it once.
CREATE TABLE budget_alerts (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    budget_id uuid NOT NULL,
    month date NOT NULL CHECK (extract(day FROM month) = 1),
    kind text NOT NULL CHECK (kind IN ('threshold', 'forecast', 'anomaly', 'incomplete')),
    -- The percentage, the day of an anomaly, and empty for the other two.
    level text NOT NULL CHECK ((level = '') = (kind IN ('forecast', 'incomplete'))),
    -- The event in the outbox; null for a threshold that was passed together with a higher one.
    event_id uuid,
    created_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (org_id, workspace_id, budget_id, month, kind, level),
    FOREIGN KEY (org_id, workspace_id, budget_id) REFERENCES budgets (org_id, workspace_id, id) ON DELETE CASCADE
);
SELECT tenancy_apply('budget_alerts', 'workspace', 'org_id', ARRAY['org_id', 'workspace_id', 'budget_id', 'month']);
