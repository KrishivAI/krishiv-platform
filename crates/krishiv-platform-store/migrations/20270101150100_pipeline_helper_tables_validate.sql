-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
-- Validates the check of 20270101150000 under a lock that lets reads and writes go on.
SET lock_timeout = '5s';

ALTER TABLE objects VALIDATE CONSTRAINT objects_helper_is_a_table;
