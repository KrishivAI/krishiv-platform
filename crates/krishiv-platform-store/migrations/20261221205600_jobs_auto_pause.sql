-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
-- A job pauses itself after failed runs in a row (CG-2).
SET lock_timeout = '5s';

-- When the job was last resumed: a run that ended before it counts no more.
ALTER TABLE jobs ADD COLUMN resumed_at timestamptz;
-- A job's ended runs, newest first.
CREATE INDEX runs_job_ended ON runs (org_id, workspace_id, job_id, ended_at DESC) WHERE ended_at IS NOT NULL;

-- The Sweeper pauses as the cross-organization role, under the job's holder's settings.
GRANT UPDATE (paused, version, updated_at) ON jobs TO krishiv_platform_xorg;
GRANT UPDATE (enabled, updated_at) ON job_triggers TO krishiv_platform_xorg;
