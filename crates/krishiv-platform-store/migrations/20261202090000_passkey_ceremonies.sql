-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv authors
-- A WebAuthn ceremony between its `:begin` and its `:finish` (section 6a rules 2 and 5): webauthn-rs's state, which
-- holds the challenge, kept on the server so a challenge answers once. `register` is `POST /me/credentials/passkey:*`
-- (the person's own session began it); `second_step` is `/auth/passkey:*` after a password, bound to that sign-in's
-- step (`sign_in_steps.hash`); `sign_in` is a passkey alone, whose person the authenticator names at the finish. The
-- finish deletes the row whatever it answers; five minutes, as a step; a row past its end is left for the
-- housekeeping sweep and never answered.
SET lock_timeout = '5s';

CREATE TABLE passkey_ceremonies (
    org_id uuid NOT NULL,
    id uuid NOT NULL,
    kind text NOT NULL CHECK (kind IN ('register', 'second_step', 'sign_in')),
    principal_id uuid,
    -- The step a `second_step` ceremony belongs to (the SHA-256 that `sign_in_steps.hash` stores).
    step_hash bytea CHECK (octet_length(step_hash) = 32),
    -- webauthn-rs's PasskeyRegistration, PasskeyAuthentication or DiscoverableAuthentication.
    state jsonb NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    expires_at timestamptz NOT NULL,
    PRIMARY KEY (org_id, id),
    FOREIGN KEY (org_id, principal_id) REFERENCES principals (org_id, id),
    CHECK ((kind = 'sign_in') = (principal_id IS NULL)),
    CHECK ((kind = 'second_step') = (step_hash IS NOT NULL))
);
CREATE INDEX passkey_ceremonies_principal ON passkey_ceremonies (org_id, principal_id);
SELECT tenancy_apply('passkey_ceremonies', 'organization', xorg_select => ARRAY['org_id', 'principal_id', 'expires_at']);
