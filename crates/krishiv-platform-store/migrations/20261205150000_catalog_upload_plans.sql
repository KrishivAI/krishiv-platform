-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv authors
-- An upload's declared plan (catalog.md section 5.4.3 "Bounded before the commit"): its start names the file's
-- size and each part's size and SHA-256, recorded with `upload_id`. Part i (from 1) is element i of both arrays.
-- A part URL is made only for a declared part and signs its size and checksum; the folder store's proxy checks
-- both itself. The checks the start makes (sizes, at least 5 MiB but the last, sum) are the catalog's; the table
-- keeps the bounds a row can never pass.
SET lock_timeout = '5s';

ALTER TABLE file_write_handles
    ADD COLUMN upload_size bigint CHECK (upload_size BETWEEN 0 AND 5000000000),
    ADD COLUMN upload_part_sizes bigint[],
    ADD COLUMN upload_part_sha256 text[],
    ADD CHECK ((upload_size IS NULL) = (upload_part_sizes IS NULL)
               AND (upload_size IS NULL) = (upload_part_sha256 IS NULL)),
    ADD CHECK (upload_part_sizes IS NULL
               OR (cardinality(upload_part_sizes) BETWEEN 1 AND 1000
                   AND cardinality(upload_part_sha256) = cardinality(upload_part_sizes))),
    ADD CHECK (upload_id IS NULL OR upload_size IS NOT NULL);
