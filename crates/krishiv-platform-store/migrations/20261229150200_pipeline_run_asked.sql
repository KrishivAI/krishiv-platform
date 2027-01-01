-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI

-- When the engine was asked to start the run of a pipeline, the first time and the last. It is written before the
-- engine is asked, so that a stop knows whether a run may be on its way although no answer came.
SET lock_timeout = '5s';

ALTER TABLE updates
    ADD COLUMN asked_at timestamptz,
    ADD COLUMN asked_last_at timestamptz;
