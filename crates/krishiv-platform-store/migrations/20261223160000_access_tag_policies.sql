-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
-- Tag policies (ID-2, `design/platform-id2-governed-tags.md` section 4): a policy belongs to a tag and says what a
-- compute shows of what carries it, a mask for a column or a row filter for a table. A new table only: nothing
-- existing is locked past the catalog change.
SET lock_timeout = '5s';

-- `value` NULL: every value of the tag, and the tag without one; otherwise one of its allowed values (the API checks
-- it in the transaction that locks the tag row). `expression`: SQL that the API checked when it was saved.
-- `except_team_ids`: the teams the policy does not apply to; one deleted since matches nobody. A tag's policies go
-- with it.
CREATE TABLE tag_policies (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    id uuid NOT NULL,
    tag_id uuid NOT NULL,
    value text CHECK (value IS NULL OR char_length(value) BETWEEN 1 AND 255),
    kind text NOT NULL CHECK (kind IN ('mask', 'row_filter')),
    expression text NOT NULL CHECK (char_length(expression) BETWEEN 1 AND 4000),
    except_team_ids uuid[] NOT NULL DEFAULT '{}' CHECK (
        cardinality(except_team_ids) <= 100 AND array_position(except_team_ids, NULL) IS NULL
    ),
    created_by uuid NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (org_id, workspace_id, id),
    FOREIGN KEY (org_id, workspace_id, tag_id) REFERENCES tags (org_id, workspace_id, id) ON DELETE CASCADE
);
-- The list of a tag's policies, and the checker's read by the tags of one path.
CREATE INDEX tag_policies_tag ON tag_policies (org_id, workspace_id, tag_id, created_at, id);
SELECT tenancy_apply('tag_policies', 'workspace');
