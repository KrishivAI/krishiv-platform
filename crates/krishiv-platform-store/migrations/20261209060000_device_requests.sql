-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv authors
-- The CLI's device sign-in (section 6a rows `/auth/device`, `/auth/token` and `/me/device-requests/{user_code}`; RFC
-- 8628; queue row ID1-9). `POST /auth/device` makes a row with two secrets, kept as their SHA-256: the device code
-- the CLI polls `/auth/token` with, and the user code a person types on the device page (8 characters from a
-- 20-letter alphabet, so its lookups are rate limited). A row is good 10 minutes and once: `pending` until a person
-- approves or denies it, `approved` until the device redeems it for a CLI token (in the redeeming transaction, which
-- locks the row), then `redeemed`. `polled_at` is the last poll, for RFC 8628's `slow_down`. A row past `expires_at`
-- answers as absent and is pruned by the next `POST /auth/device`.
SET lock_timeout = '5s';

CREATE TABLE device_requests (
    org_id uuid NOT NULL,
    id uuid NOT NULL,
    device_hash bytea NOT NULL CHECK (octet_length(device_hash) = 32),
    user_hash bytea NOT NULL CHECK (octet_length(user_hash) = 32),
    -- The name the CLI gave (`DeviceStart.client_name`, 1 to 200 characters) and its peer address when the
    -- listener gives one: what the device page shows.
    client_name text NOT NULL CHECK (char_length(client_name) BETWEEN 1 AND 200),
    address text CHECK (char_length(address) <= 64),
    requested_at timestamptz NOT NULL DEFAULT now(),
    expires_at timestamptz NOT NULL,
    state text NOT NULL DEFAULT 'pending' CHECK (state IN ('pending', 'approved', 'denied', 'redeemed')),
    -- The person who approved or denied it; the token is that person's.
    principal_id uuid,
    decided_at timestamptz,
    polled_at timestamptz,
    PRIMARY KEY (org_id, id),
    FOREIGN KEY (org_id, principal_id) REFERENCES principals (org_id, id),
    CHECK ((state = 'pending') = (principal_id IS NULL)),
    CHECK ((state = 'pending') = (decided_at IS NULL)),
    CHECK (expires_at > requested_at)
);
CREATE UNIQUE INDEX device_requests_device ON device_requests (org_id, device_hash);
-- A new user code that meets a kept one is drawn again (the handler's retry); expired rows are pruned.
CREATE UNIQUE INDEX device_requests_user ON device_requests (org_id, user_hash);
CREATE INDEX device_requests_expires ON device_requests (org_id, expires_at);
SELECT tenancy_apply('device_requests', 'organization', xorg_select => ARRAY['org_id', 'id', 'principal_id', 'expires_at']);
