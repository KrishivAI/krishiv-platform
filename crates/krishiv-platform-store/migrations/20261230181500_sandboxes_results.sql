-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI

-- The files of a task that are kept when its command has ended: [{"path", "name", "max_size"}]. Not what is in them.
-- In the row, so that a manager that did not start the sandbox keeps them too.
SET lock_timeout = '5s';

ALTER TABLE sandboxes ADD COLUMN results jsonb NOT NULL DEFAULT '[]';

-- The names of those that are kept. A write that was given up on can still reach the store: a file there whose name is
-- not in this list is no result.
ALTER TABLE sandboxes ADD COLUMN results_kept text[] NOT NULL DEFAULT '{}';
-- The run they are of, set with the first name: the row stays until the logs of that run, and the results beside them,
-- are deleted. `requested_by` holds the run only as the API writes it.
ALTER TABLE sandboxes ADD COLUMN results_run uuid;
-- The manager's own transactions write both.
GRANT UPDATE (results_kept, results_run) ON sandboxes TO krishiv_platform_xorg;
