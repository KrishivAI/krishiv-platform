-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
--
-- records_member_null: a query's row that the platform writes before the submit has no member yet. On a compute of
-- several members nobody knows which one will run the statement until one of them sends an event.

SET lock_timeout = '5s';

ALTER TABLE query_live ALTER COLUMN member_id DROP NOT NULL;
-- Such a row can end without an engine event, so its history row has no member either.
ALTER TABLE query_history ALTER COLUMN member_id DROP NOT NULL;

-- The ingest loop sets the member of a row that has none. `records_ingest` left this column out of the role's update
-- so that a query stays on its member; the loop's statement now keeps that rule (`WHERE member_id IS NULL`).
GRANT UPDATE (member_id) ON query_live TO krishiv_platform_xorg;
-- Whether the query's start was read: a late `Started` and the start in the end record fill only a start that is
-- missing. A time, no content.
GRANT SELECT (started_at) ON query_live TO krishiv_platform_xorg;
