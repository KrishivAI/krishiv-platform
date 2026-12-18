-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv authors
-- Two columns of a person the console's shapes read (2026-11-30 21:58 and 2026-12-01 00:53):
-- `last_sign_in_at`, set when a session is opened (`Person.last_sign_in_at`, `GET /api/v1/org/people`);
-- `time_zone`, the person's own IANA name or null to follow the browser (`Me.time_zone`, `PATCH /api/v1/me`). The
-- handler checks the name against the server's zone list (`400 time_zone`); the table only bounds its length.
SET lock_timeout = '5s';

ALTER TABLE principals
    ADD COLUMN last_sign_in_at timestamptz,
    ADD COLUMN time_zone text CHECK (char_length(time_zone) BETWEEN 1 AND 64),
    ADD CHECK (kind = 'person' OR (last_sign_in_at IS NULL AND time_zone IS NULL));
