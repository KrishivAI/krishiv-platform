-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv authors
--
-- records_statement_history (J6-D): a statement run's platform end. The statement housekeeping (computes
-- `statements`, the install's housekeeping loop) ends a lost or unanswered statement as the cross-organization role
-- under the row's holder, and in the same transaction writes the query's `query_live` row `ended` (`ended_by =
-- platform`) and its `query_history` row. The history insert is `records_history`'s content grant; this is the live
-- row's. INSERT only, as column grants: every column but `updated_at` (its default), the same list the ingest loop
-- (AU-T2) grants for its upsert, so a column a later migration adds is granted only by its own line. The role reads
-- back the row key alone (its `SELECT` of `records_query_live`), never a content column, and updates no live row.
-- The testkit catalog check lists the columns in `XORG_COLUMN_GRANTS`.
SET lock_timeout = '5s';

DO $grant$
BEGIN
    EXECUTE format('GRANT INSERT (%s) ON query_live TO krishiv_platform_xorg', (
        SELECT string_agg(quote_ident(attname), ', ' ORDER BY attnum) FROM pg_attribute
        WHERE attrelid = 'query_live'::regclass AND attnum > 0 AND NOT attisdropped
          AND attname <> 'updated_at'));
END
$grant$;

-- The query history's `statement_id` (J6-D): records' queries find a query's statement by the query key the
-- statement sent (`compute_id`, `session_id`, `operation_id`, compared as the query tables' text), once per
-- listed row.
CREATE INDEX console_statements_query
    ON console_statements (org_id, workspace_id, (operation_id::text), (session_id::text), (compute_id::text));
