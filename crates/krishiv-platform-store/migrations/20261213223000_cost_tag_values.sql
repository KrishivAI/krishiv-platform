-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
--
-- cost_tag_values: the values of a cost tag key that count
-- under their own name in a month. Clients choose their values, so only the first 1,000 that a client brings are
-- admitted; `krishiv_platform_store::cost_tag_values` is the only writer and holds the rule.

SET lock_timeout = '5s';

CREATE TABLE cost_tag_values (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    -- The first day of the UTC month of the hours that the value counts in.
    month date NOT NULL CHECK (extract(day FROM month) = 1),
    key text NOT NULL,
    value text NOT NULL CHECK (value <> ''),
    -- Who brought it: a client, a compute or job it is set on, or a budget that names it.
    source text NOT NULL CHECK (source IN ('client', 'object', 'budget')),
    -- Whether a client brought it first. It keeps its place among the 1,000 then, whatever `source` becomes.
    counted boolean NOT NULL,
    PRIMARY KEY (org_id, workspace_id, month, key, value),
    FOREIGN KEY (org_id, workspace_id) REFERENCES workspaces (org_id, id),
    CHECK (counted OR source <> 'client')
);
-- Housekeeping deletes by the month and reads no value.
SELECT tenancy_apply('cost_tag_values', 'workspace', 'org_id', ARRAY['org_id', 'workspace_id', 'month']);
