-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
-- A webhook's signing secret, sealed, in the endpoint's own row: the current one and, while a rotation lasts, the
-- one before it.
--
-- `*_org_key_version` repeats the version the sealed bytes name, so that a key's rows can be counted; the sender
-- reads it from the bytes, never from here. The generation is part of what the bytes are bound to, so the previous
-- secret copied into the current columns does not open.
--
-- `secret_ref` and its two companions named an entry of a store that was never made, so no row was ever written by
-- a release. They stay for one release, unread, and a row has one or the other. The table is empty in every
-- install; the checks are validated by the next migration.
SET lock_timeout = '5s';

ALTER TABLE webhook_endpoints
    ALTER COLUMN secret_ref DROP NOT NULL,
    ADD COLUMN signing_sealed bytea,
    ADD COLUMN signing_org_key_version integer,
    ADD COLUMN signing_generation bigint,
    ADD COLUMN previous_sealed bytea,
    ADD COLUMN previous_org_key_version integer,
    ADD COLUMN previous_generation bigint,
    ADD COLUMN previous_valid_until timestamptz,
    ADD CONSTRAINT webhook_endpoints_signing_check
        CHECK (num_nulls(signing_sealed, signing_org_key_version, signing_generation) IN (0, 3)
               AND (signing_sealed IS NOT NULL OR secret_ref IS NOT NULL)
               AND signing_generation >= 1) NOT VALID,
    ADD CONSTRAINT webhook_endpoints_previous_check
        CHECK (num_nulls(previous_sealed, previous_org_key_version, previous_generation, previous_valid_until) IN (0, 4)
               AND (previous_sealed IS NULL OR signing_sealed IS NOT NULL)
               AND previous_generation < signing_generation) NOT VALID;
