-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
-- Sign-in of an MCP client (OAuth 2.1 with PKCE): the clients that registered themselves, the consents with
-- their codes, and the refresh tokens. Codes and tokens are kept as their SHA-256 only. These are organization
-- tables: a code's text names its organization, and a person's consents end in every workspace at once.
SET lock_timeout = '5s';

CREATE TABLE oauth_clients (
    org_id uuid NOT NULL,
    id uuid NOT NULL,
    -- As the client states it. Nothing verifies it, so every page that shows it says so.
    name text NOT NULL CHECK (char_length(name) BETWEEN 1 AND 200),
    -- Loopback addresses only.
    redirect_uris text[] NOT NULL CHECK (cardinality(redirect_uris) BETWEEN 1 AND 8),
    address text CHECK (char_length(address) <= 64),
    registered_at timestamptz NOT NULL DEFAULT now(),
    -- When a person first consented. A client nobody consented to is removed after 24 hours.
    consented_at timestamptz,
    PRIMARY KEY (org_id, id)
);
CREATE INDEX oauth_clients_unused ON oauth_clients (org_id, registered_at) WHERE consented_at IS NULL;
SELECT tenancy_apply('oauth_clients', 'organization', xorg_select => ARRAY['org_id', 'id', 'registered_at']);

-- One consent of one person to one client for one workspace, with its one code. Everything the consent gave hangs from
-- this row and goes with it: deleting it ends the refresh tokens and the live access tokens.
CREATE TABLE oauth_consents (
    org_id uuid NOT NULL,
    id uuid NOT NULL,
    client_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    principal_id uuid NOT NULL,
    redirect_uri text NOT NULL,
    -- The `S256` challenge, 43 characters.
    challenge text NOT NULL CHECK (char_length(challenge) = 43),
    code_hash bytea NOT NULL CHECK (octet_length(code_hash) = 32),
    redeemed_at timestamptz,
    -- The code's end; once it is redeemed, the end of the consent, which no refresh moves.
    expires_at timestamptz NOT NULL,
    PRIMARY KEY (org_id, id),
    UNIQUE (org_id, code_hash),
    -- What an access token's row points at: a token is never of another workspace than its consent.
    UNIQUE (org_id, workspace_id, id),
    FOREIGN KEY (org_id, client_id) REFERENCES oauth_clients (org_id, id) ON DELETE CASCADE,
    FOREIGN KEY (org_id, workspace_id) REFERENCES workspaces (org_id, id),
    FOREIGN KEY (org_id, principal_id) REFERENCES principals (org_id, id)
);
CREATE INDEX oauth_consents_client ON oauth_consents (org_id, client_id);
CREATE INDEX oauth_consents_principal ON oauth_consents (org_id, principal_id);
SELECT tenancy_apply('oauth_consents', 'organization', xorg_select => ARRAY['org_id', 'principal_id', 'expires_at']);
-- Housekeeping's sweep of ended sign-in rows (`store.sign_in_expired`), one organization at a time under its settings.
GRANT DELETE ON oauth_consents TO krishiv_platform_xorg;
CREATE INDEX oauth_consents_expires ON oauth_consents (expires_at);

CREATE TABLE oauth_refresh_tokens (
    org_id uuid NOT NULL,
    token_hash bytea NOT NULL CHECK (octet_length(token_hash) = 32),
    consent_id uuid NOT NULL,
    -- A used one stays until the consent ends, so that its second use is seen.
    used_at timestamptz,
    PRIMARY KEY (org_id, token_hash),
    FOREIGN KEY (org_id, consent_id) REFERENCES oauth_consents (org_id, id) ON DELETE CASCADE
);
CREATE INDEX oauth_refresh_tokens_consent ON oauth_refresh_tokens (org_id, consent_id);
SELECT tenancy_apply('oauth_refresh_tokens', 'organization', xorg_select => ARRAY['org_id', 'consent_id']);

-- The consent a token came from; null for one that came from none. The key is added NOT VALID, so the lock is held only
-- for the catalog change: 20261219153100 validates it and 20261219153200 builds its index while tokens are written.
ALTER TABLE mcp_token_ids
    ADD COLUMN consent_id uuid,
    ADD CONSTRAINT mcp_token_ids_consent_fkey FOREIGN KEY (org_id, workspace_id, consent_id)
        REFERENCES oauth_consents (org_id, workspace_id, id) ON DELETE CASCADE NOT VALID;
