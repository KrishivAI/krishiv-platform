-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI

-- The files of a task that are kept when its command has ended: [{"path", "name", "max_size"}]. Not what is in them.
-- In the row, so that a manager that did not start the sandbox keeps them too.
SET lock_timeout = '5s';

ALTER TABLE sandboxes ADD COLUMN results jsonb NOT NULL DEFAULT '[]';

-- The names of those that are kept. A write that was given up on can still reach the store: a file there whose name is
-- not in this list is no result.
ALTER TABLE sandboxes ADD COLUMN results_kept text[] NOT NULL DEFAULT '{}';
-- The manager's own transactions write it.
GRANT UPDATE (results_kept) ON sandboxes TO krishiv_platform_xorg;
