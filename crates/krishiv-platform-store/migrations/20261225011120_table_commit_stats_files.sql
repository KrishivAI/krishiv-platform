-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
-- TM-S: the file counts of a table's snapshot summaries, for its health score without a scan.
SET lock_timeout = '5s';

-- `total-data-files` and `total-delete-files`, null when the summary said nothing readable and on every row written
-- before this migration: a table's counts are known after its next commit.
ALTER TABLE table_commit_stats
    ADD COLUMN total_data_files bigint,
    ADD COLUMN total_delete_files bigint;
