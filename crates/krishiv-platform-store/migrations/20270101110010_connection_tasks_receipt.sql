-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
-- What a task's answer with the password carries and a report that its test passed has to repeat. NULL until the value
-- went out.
SET lock_timeout = '5s';

ALTER TABLE connection_tasks ADD COLUMN receipt uuid;
