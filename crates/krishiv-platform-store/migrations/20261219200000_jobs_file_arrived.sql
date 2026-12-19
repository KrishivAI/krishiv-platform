-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
-- The `file_arrived` trigger: a file written under a volume's folder starts a job.
SET lock_timeout = '5s';

-- `volume_ref` is the watched volume (`vol_…`, as the `file.written` event names it) and `volume_prefix` the folder
-- inside it, both found when the trigger is saved, so a rename of the volume does not break it. No foreign key:
-- a volume that is gone leaves the trigger, which then never fires.
ALTER TABLE job_triggers ADD COLUMN volume_ref text, ADD COLUMN volume_prefix text;
