-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
--
-- records_usage_day_sums: the running time that
-- costs, per UTC day, for what a budget can be set on. Every write of `usage_hours` changes these sums in its own
-- transaction, so that a budget never reads a month of hours.

SET lock_timeout = '5s';

CREATE TABLE usage_day_sums (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    -- `workspace` (its value is empty), `compute`, `team`, `job`, or `tag:` and the key of a cost tag.
    dimension text NOT NULL CHECK (dimension IN ('workspace', 'compute', 'team', 'job') OR dimension LIKE 'tag:_%'),
    value text NOT NULL,
    day date NOT NULL,
    compute_size text NOT NULL,
    -- 0 for a size whose cores are not known: its time is in no figure of core hours, and the reader names the size.
    size_cores integer NOT NULL CHECK (size_cores >= 0),
    -- All hours, and those that are final. Below zero when a correction takes more from a value than the day has.
    quantity_us bigint NOT NULL,
    final_us bigint NOT NULL,
    PRIMARY KEY (org_id, workspace_id, dimension, value, day, compute_size, size_cores),
    FOREIGN KEY (org_id, workspace_id) REFERENCES workspaces (org_id, id)
);
-- Housekeeping deletes by the day and reads no figure.
SELECT tenancy_apply('usage_day_sums', 'workspace', 'org_id', ARRAY['org_id', 'workspace_id', 'day']);
