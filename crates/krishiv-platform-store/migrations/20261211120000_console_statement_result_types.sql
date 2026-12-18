-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv authors
-- J6 result pages ("Result types"): the result's Spark types as the engine's schema states them (interval fields, a
-- time's precision, a string's collation), which the Arrow batches do not carry. The engine sends the schema once,
-- in the result's first response: the first page reads it and keeps it here, later pages read it back. Types only,
-- never a value of the result; NULL until the first page. The housekeeping loop never reads it.
SET lock_timeout = '5s';

ALTER TABLE console_statements
    ADD COLUMN result_types jsonb CHECK (octet_length(result_types::text) <= 262144);
