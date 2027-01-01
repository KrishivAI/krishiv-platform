-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
--
-- The version of the file a load reads, fixed when its number is issued: a repeat of the number reads the same bytes.
-- Both are empty for a load from a connection. There is no foreign key: the row outlives the file.

SET lock_timeout = '5s';

ALTER TABLE ingest_loads
    ADD COLUMN file_id uuid,
    ADD COLUMN file_version text,
    ADD CONSTRAINT ingest_loads_file CHECK ((file_id IS NULL) = (file_version IS NULL));
