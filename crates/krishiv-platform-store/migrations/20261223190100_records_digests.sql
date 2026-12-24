-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
--
-- The daily audit digests of the cloud edition (design: audit, section 11): one per holder and day, the holder an
-- organization (`org`) or one of its workspaces (its id). An organization table, so a workspace's purge keeps the
-- digests of its days.
SET lock_timeout = '5s';

CREATE TABLE audit_digests (
    org_id uuid NOT NULL REFERENCES organizations (id),
    holder text NOT NULL,
    -- A UTC day.
    day date NOT NULL,
    row_count bigint NOT NULL CHECK (row_count >= 0),
    sha256 bytea NOT NULL CHECK (octet_length(sha256) = 32),
    -- The organization's digest of the day before; the organization's rows only.
    previous_sha256 bytea CHECK (previous_sha256 IS NULL OR holder = 'org' AND octet_length(previous_sha256) = 32),
    -- The files the digest's rows are in, once they are written to locked storage.
    files jsonb NOT NULL DEFAULT '[]',
    PRIMARY KEY (org_id, holder, day)
);
SELECT tenancy_apply('audit_digests', 'organization', 'org_id', ARRAY['org_id']);
-- A digest is written once: the application role names its files later and changes nothing else (the testkit's
-- `APP_KEEPS`).
REVOKE UPDATE, DELETE ON audit_digests FROM krishiv_platform_app;
GRANT UPDATE (files) ON audit_digests TO krishiv_platform_app;
