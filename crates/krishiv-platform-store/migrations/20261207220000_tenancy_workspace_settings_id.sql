-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv authors
-- A setting's own id (TN1-1): the subject of its `workspace_setting.set` events, stable for the row's life. Made
-- by `gen_random_uuid()` (core since PostgreSQL 13), not hashed in SQL: `md5()` fails on a FIPS host.
SET lock_timeout = '5s';
ALTER TABLE workspace_settings ADD COLUMN id uuid NOT NULL DEFAULT gen_random_uuid();
