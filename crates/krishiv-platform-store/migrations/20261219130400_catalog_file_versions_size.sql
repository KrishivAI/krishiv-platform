-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv authors
-- CT-T5: a version's bytes, which a file's history shows (catalog.md section 5.4.4). The handle of a save has them
-- too, but goes after 7 days. Null for a rename and a delete, which bring no bytes, and for a version made before
-- this column: no release has had a route that writes one.
SET lock_timeout = '5s';

ALTER TABLE file_versions
    ADD COLUMN size bigint CHECK (size >= 0);
