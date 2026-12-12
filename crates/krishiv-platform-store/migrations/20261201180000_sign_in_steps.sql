-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv authors
-- A password sign-in whose second step is still to come (`second_step`): the cookie `krishiv_step` names it by the
-- SHA-256 of its text, as a session's cookie does. It is not a session: no route but the second step's
-- (`/auth/totp`, `/auth/passkey:*`) reads it, so a password alone reaches nothing. Five minutes, five wrong second
-- steps; the second step deletes the row in the transaction that opens the full session. A row past its end is left
-- for the housekeeping sweep, as a session's is; the steps never answer it.
SET lock_timeout = '5s';

CREATE TABLE sign_in_steps (
    org_id uuid NOT NULL,
    hash bytea NOT NULL CHECK (octet_length(hash) = 32),
    principal_id uuid NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    expires_at timestamptz NOT NULL,
    -- Wrong second steps so far; the fifth deletes the row.
    tries smallint NOT NULL DEFAULT 0 CHECK (tries BETWEEN 0 AND 5),
    PRIMARY KEY (org_id, hash),
    FOREIGN KEY (org_id, principal_id) REFERENCES principals (org_id, id)
);
-- A deactivation and an admin's reset end a person's steps with their sessions.
CREATE INDEX sign_in_steps_principal ON sign_in_steps (org_id, principal_id);
SELECT tenancy_apply('sign_in_steps', 'organization', xorg_select => ARRAY['org_id', 'principal_id', 'expires_at']);
