-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
-- The statements that wrote a metric view before `created_by_statement`, newest first: a retry of one of them
-- answers without writing its definition over a later one.
SET lock_timeout = '5s';

ALTER TABLE metric_views
    ADD COLUMN earlier_statements uuid[] NOT NULL DEFAULT '{}' CHECK (cardinality(earlier_statements) <= 100);
