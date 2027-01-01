-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
-- The last version number that a secret gave. A version that waits for a connection's test is deleted when the test
-- does not pass; without this its number would come again and name another value. 0 on the secrets that are there
-- already and on new ones: the writer takes the larger of this and `current_version`, so a release that does not know
-- the column goes on writing beside this one.
SET lock_timeout = '5s';

ALTER TABLE secrets ADD COLUMN last_version bigint NOT NULL DEFAULT 0;
