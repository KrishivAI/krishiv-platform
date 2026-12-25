-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv authors
-- A volume's version retention (catalog.md section 5.4.1): how many versions of a file are kept, and for how many
-- days. The trim removes a version that is past either limit.
SET lock_timeout = '5s';

ALTER TABLE volumes
    ADD COLUMN versions_keep integer NOT NULL DEFAULT 30 CHECK (versions_keep > 0),
    ADD COLUMN versions_keep_days integer NOT NULL DEFAULT 30 CHECK (versions_keep_days BETWEEN 1 AND 36500);
