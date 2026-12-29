-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
--
-- records_query_errors (OT-3): the engine's message and SQLSTATE of a failed statement the platform submitted, under
-- the query's key. The route that settles the failure writes it; the query record answers it only to the principal
-- who ran the query. A table of its own and not columns of `query_history`: the engine's events may make the history
-- row before the platform learns of the failure, and no role updates a record. Partitioned by day and listed in
-- `records_partitioned_tables` (class `history`), so it is kept no longer than the query's statement text.

SET lock_timeout = '5s';

-- A repeated settle of one failure adds a row; the read takes the newest.
CREATE TABLE query_errors (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    compute_id text NOT NULL,
    session_id text NOT NULL,
    query_id text NOT NULL,
    recorded_at timestamptz NOT NULL DEFAULT now(),
    owner_principal uuid NOT NULL,
    error_sqlstate text CHECK (error_sqlstate ~ '^[0-9A-Z]{5}$'),
    error_message text NOT NULL CHECK (octet_length(error_message) <= 16384),
    PRIMARY KEY (org_id, workspace_id, compute_id, session_id, query_id, recorded_at),
    FOREIGN KEY (org_id, workspace_id) REFERENCES workspaces (org_id, id)
) PARTITION BY RANGE (recorded_at);
-- The cross-organization role: the workspace purge's and the retention delete's. It reads no message.
SELECT tenancy_apply('query_errors', 'workspace', 'org_id', ARRAY['org_id', 'workspace_id', 'recorded_at']);
INSERT INTO records_partitioned_tables (tbl, class, holder, partition_column, export_cursor)
VALUES ('query_errors', 'history', 'workspace', 'recorded_at', 'none');

SELECT records_partition_ensure();
