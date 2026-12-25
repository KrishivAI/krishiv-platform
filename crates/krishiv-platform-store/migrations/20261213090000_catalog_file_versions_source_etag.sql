-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
-- The `ETag` of the object a rename moved, written with the copy's record while the
-- row is still `pending`: the old key is then cleared of that object alone, also by a worker that starts after a
-- crash, and a file that takes the old path waits until it is.
-- The check reads the whole table under its lock: no released version writes a row here. On a table that has grown,
-- add such a check NOT VALID and validate it in a migration of its own.
SET lock_timeout = '5s';

ALTER TABLE file_versions
    ADD COLUMN source_etag text CHECK (source_etag IS NULL OR kind = 'rename');
