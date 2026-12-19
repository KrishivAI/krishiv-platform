-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
-- The steps of a deployment that failed since its last good one: they set how long it waits, and end it.
ALTER TABLE project_deployments ADD COLUMN step_failures smallint NOT NULL DEFAULT 0 CHECK (step_failures >= 0);
