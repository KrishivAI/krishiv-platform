-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
--
-- query_live_progress: what a running query has used so far, from its `Progress` events. An object with one entry
-- per worker ("" is the member itself), each the worker's newest sample: its number, its time and its counters, a
-- counter that was not counted null. The end record's exact count replaces it in `query_history`.
-- `progress_partial`: a worker's sample was not kept (too many workers, or its id is too long), so a sum over
-- `progress` is too low.

SET lock_timeout = '5s';

ALTER TABLE query_live
    ADD COLUMN progress jsonb,
    ADD COLUMN progress_partial boolean NOT NULL DEFAULT false;

-- The ingest loop keeps the newest sample of each worker, so it reads what is there. Numbers only, no content.
GRANT SELECT (progress, progress_partial), INSERT (progress, progress_partial), UPDATE (progress, progress_partial)
    ON query_live TO krishiv_platform_xorg;
