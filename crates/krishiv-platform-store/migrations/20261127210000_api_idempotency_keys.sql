-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv authors
-- `idempotency_keys` (API0-2): the answers of `POST` requests sent with an `Idempotency-Key`. ; An organization
-- table: a key is one principal's in one organization, whatever workspace the request named (the request's hash
-- covers its path).
SET lock_timeout = '5s';

CREATE TABLE idempotency_keys (
    org_id uuid NOT NULL REFERENCES organizations (id),
    principal_id uuid NOT NULL,
    key text NOT NULL CHECK (length(key) BETWEEN 1 AND 255),
    -- SHA-256 of the method, the path with its query and the body.
    request_hash bytea NOT NULL CHECK (length(request_hash) = 32),
    state text NOT NULL CHECK (state IN ('reserved', 'done')),
    -- A fresh one on every reservation and take-over: the change's transaction stores its answer only while the
    -- row still carries its own.
    reservation_id uuid NOT NULL,
    -- From the clock of decisions (the lease is a decision).
    lease_until timestamptz NOT NULL,
    status smallint CHECK (status BETWEEN 100 AND 599),
    -- NULL for an answer without a body (a `204`).
    answer jsonb,
    -- The answer's `Location` and `ETag`, replayed with it.
    location text,
    etag text,
    created_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (org_id, principal_id, key),
    CHECK ((state = 'done') = (status IS NOT NULL)),
    CHECK (state = 'done' OR answer IS NULL)
);
SELECT tenancy_apply('idempotency_keys', 'organization');
