-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
-- CO-1 piece 5: a job's owner team and cost tags, and the copy a run keeps of both.
--
-- Both are fields of the job beside `run_as`, not of its versioned definition: a change raises `jobs.version` and makes
-- no new job version. The team is a principal of kind `team`; the foreign key proves the organization, the routes check
-- the kind. A team that owns a job cannot be deleted (the team's delete counts the jobs and answers 409), and a delete
-- that comes between meets this key and gets the same answer.
--
-- A run copies both when it is inserted and holds no foreign key: a run outlives its job and its team, and a job changed
-- after a run does not change that run.
--
-- The constraints are added NOT VALID, so no row is read under this file's locks; the next file validates them. The index
-- is built in the file after that.
SET lock_timeout = '5s';

ALTER TABLE jobs
    ADD COLUMN owner_team_id uuid,
    ADD COLUMN cost_tags jsonb NOT NULL DEFAULT '{}',
    ADD CONSTRAINT jobs_cost_tags_object CHECK (jsonb_typeof(cost_tags) = 'object') NOT VALID,
    ADD CONSTRAINT jobs_owner_team_fk FOREIGN KEY (org_id, owner_team_id) REFERENCES principals (org_id, id) NOT VALID;

ALTER TABLE runs
    ADD COLUMN owner_team_id uuid,
    ADD COLUMN cost_tags jsonb NOT NULL DEFAULT '{}',
    ADD CONSTRAINT runs_cost_tags_object CHECK (jsonb_typeof(cost_tags) = 'object') NOT VALID;
