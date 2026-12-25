-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
-- What the scans of a table were like, from the reports engines send over the Iceberg REST catalog.
SET lock_timeout = '5s';

-- One row per table and day (UTC): each report adds to it. The numbers are the reporting client's word: never billing,
-- quota or access input. History, as `table_commit_stats`: no key to the table.
CREATE TABLE table_scan_stats (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    table_id uuid NOT NULL,
    day date NOT NULL,
    scans bigint NOT NULL CHECK (scans > 0),
    result_data_files bigint NOT NULL DEFAULT 0 CHECK (result_data_files >= 0),
    result_delete_files bigint NOT NULL DEFAULT 0 CHECK (result_delete_files >= 0),
    total_file_bytes bigint NOT NULL DEFAULT 0 CHECK (total_file_bytes >= 0),
    skipped_data_files bigint NOT NULL DEFAULT 0 CHECK (skipped_data_files >= 0),
    planning_ns bigint NOT NULL DEFAULT 0 CHECK (planning_ns >= 0),
    last_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (org_id, workspace_id, table_id, day),
    FOREIGN KEY (org_id, workspace_id) REFERENCES workspaces (org_id, id)
);
-- The removal of old rows reads by day over every workspace.
CREATE INDEX table_scan_stats_day_idx ON table_scan_stats (day);
SELECT tenancy_apply('table_scan_stats', 'workspace');
