-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
-- Alerts on a saved query: `alerts` (the document, its version and who it runs as), `alert_states` (what the
-- evaluator last found, one row an alert) and `alert_evaluations` (the recent evaluations). The kept versions of an
-- alert are `object_versions` rows of kind `alert`, like a saved query's and a dashboard's.
--
-- **An alert runs the statement its run-as principal saw.** `query_document` is the copy of the saved query taken
-- when that principal last saved the alert, and an evaluation runs the copy. `query_version` is the version it is a
-- copy of, which the save named: the saver has seen the text that runs as them. Without it, whoever may change the
-- saved query could run their SQL as the alert's run-as principal. `query_id` only tells the reader that the saved
-- query has changed since; it is no foreign key, because the copy outlives the query.
--
-- `enabled` is a column and not a field of the document, so restoring an old version never turns an alert on.
SET lock_timeout = '5s';

CREATE TABLE alerts (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    id uuid NOT NULL,
    name text NOT NULL CHECK (name ~ '^[a-z][a-z0-9_]{0,63}$'),
    document jsonb NOT NULL CHECK (jsonb_typeof(document) = 'object'),
    version bigint NOT NULL DEFAULT 1 CHECK (version > 0),
    enabled boolean NOT NULL DEFAULT true,
    run_as uuid NOT NULL,
    query_id uuid NOT NULL,
    query_document jsonb NOT NULL CHECK (jsonb_typeof(query_document) = 'object'),
    query_version bigint NOT NULL CHECK (query_version > 0),
    created_by uuid NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    deleted_at timestamptz,
    PRIMARY KEY (org_id, workspace_id, id),
    FOREIGN KEY (org_id, workspace_id) REFERENCES workspaces (org_id, id)
);
CREATE UNIQUE INDEX alerts_live_name ON alerts (org_id, workspace_id, name) WHERE deleted_at IS NULL;
-- The cross-organization role reads no document, statement or number of the three tables: only which alerts are due or
-- running, from `alert_states`.
SELECT tenancy_apply('alerts', 'workspace', xorg_select => ARRAY['org_id', 'workspace_id']);

-- Written by the evaluator, so an evaluation never moves the alert's `version` and an `If-Match` holds. That only the
-- evaluator writes it is an agreement of the code and no grant: the application role may.
-- `holds_since`: since when the condition has held, for the document's `for_seconds`. `statement_id`, `started_at` and
-- `alert_version`: the evaluation under way and the alert's version it is of; null between two.
CREATE TABLE alert_states (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    alert_id uuid NOT NULL,
    state text NOT NULL DEFAULT 'pending' CHECK (state IN ('pending', 'ok', 'triggered', 'no_data', 'error')),
    state_since timestamptz NOT NULL DEFAULT now(),
    holds_since timestamptz,
    next_due_at timestamptz,
    last_evaluated_at timestamptz,
    statement_id uuid,
    started_at timestamptz,
    alert_version bigint CHECK (alert_version > 0),
    CHECK (num_nulls(statement_id, started_at, alert_version) IN (0, 3)),
    PRIMARY KEY (org_id, workspace_id, alert_id),
    FOREIGN KEY (org_id, workspace_id, alert_id) REFERENCES alerts (org_id, workspace_id, id) ON DELETE CASCADE
);
CREATE INDEX alert_states_due ON alert_states (next_due_at);
SELECT tenancy_apply('alert_states', 'workspace',
                     xorg_select => ARRAY['org_id', 'workspace_id', 'alert_id', 'next_due_at', 'started_at']);

-- `observed` is the one number the condition compared (null for `any_rows`, no data and an error): a row of the
-- query's result is never kept here. `error_class` is a class name, never an engine's message.
CREATE TABLE alert_evaluations (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    alert_id uuid NOT NULL,
    id uuid NOT NULL,
    alert_version bigint NOT NULL CHECK (alert_version > 0),
    state text NOT NULL CHECK (state IN ('ok', 'triggered', 'no_data', 'error')),
    observed double precision,
    statement_id uuid,
    error_class text CHECK (char_length(error_class) <= 128),
    started_at timestamptz NOT NULL,
    ended_at timestamptz NOT NULL CHECK (ended_at >= started_at),
    PRIMARY KEY (org_id, workspace_id, alert_id, id),
    FOREIGN KEY (org_id, workspace_id, alert_id) REFERENCES alerts (org_id, workspace_id, id) ON DELETE CASCADE
);
CREATE INDEX alert_evaluations_newest
    ON alert_evaluations (org_id, workspace_id, alert_id, started_at DESC, id DESC);
SELECT tenancy_apply('alert_evaluations', 'workspace', xorg_select => ARRAY['org_id', 'workspace_id']);
