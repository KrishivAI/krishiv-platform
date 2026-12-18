-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
-- Sign-in of an MCP client (OAuth 2.1 with PKCE): the clients that registered themselves, the codes and the refresh
-- tokens. Codes and tokens are kept as their SHA-256 only. These are organization tables: the token route knows the
-- organization from the code's text, and learns the workspace from the row.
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

CREATE TABLE oauth_codes (
    org_id uuid NOT NULL,
    code_hash bytea NOT NULL CHECK (octet_length(code_hash) = 32),
    client_id uuid NOT NULL,
    redirect_uri text NOT NULL,
    -- The `S256` challenge, 43 characters.
    challenge text NOT NULL CHECK (char_length(challenge) = 43),
    workspace_id uuid NOT NULL,
    principal_id uuid NOT NULL,
    -- Every token that comes from this code has it: a code used twice ends them all.
    family_id uuid NOT NULL,
    expires_at timestamptz NOT NULL,
    redeemed_at timestamptz,
    PRIMARY KEY (org_id, code_hash),
    FOREIGN KEY (org_id, client_id) REFERENCES oauth_clients (org_id, id) ON DELETE CASCADE,
    FOREIGN KEY (org_id, workspace_id) REFERENCES workspaces (org_id, id),
    FOREIGN KEY (org_id, principal_id) REFERENCES principals (org_id, id)
);
CREATE INDEX oauth_codes_expires ON oauth_codes (org_id, expires_at);
SELECT tenancy_apply('oauth_codes', 'organization', xorg_select => ARRAY['org_id', 'principal_id', 'expires_at']);

CREATE TABLE oauth_refresh_tokens (
    org_id uuid NOT NULL,
    token_hash bytea NOT NULL CHECK (octet_length(token_hash) = 32),
    family_id uuid NOT NULL,
    client_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    principal_id uuid NOT NULL,
    -- The family's end, set at the consent: a refresh does not move it.
    expires_at timestamptz NOT NULL,
    -- A used one stays until the family ends, so that its second use is seen.
    used_at timestamptz,
    PRIMARY KEY (org_id, token_hash),
    FOREIGN KEY (org_id, client_id) REFERENCES oauth_clients (org_id, id) ON DELETE CASCADE,
    FOREIGN KEY (org_id, workspace_id) REFERENCES workspaces (org_id, id),
    FOREIGN KEY (org_id, principal_id) REFERENCES principals (org_id, id)
);
CREATE INDEX oauth_refresh_tokens_family ON oauth_refresh_tokens (org_id, family_id);
CREATE INDEX oauth_refresh_tokens_principal ON oauth_refresh_tokens (org_id, principal_id);
CREATE INDEX oauth_refresh_tokens_expires ON oauth_refresh_tokens (org_id, expires_at);
SELECT tenancy_apply('oauth_refresh_tokens', 'organization',
                     xorg_select => ARRAY['org_id', 'family_id', 'principal_id', 'expires_at']);

-- The family of the sign-in a token came from; null for one that came from none.
ALTER TABLE mcp_token_ids ADD COLUMN family_id uuid;
CREATE INDEX mcp_token_ids_family ON mcp_token_ids (org_id, workspace_id, family_id) WHERE family_id IS NOT NULL;
