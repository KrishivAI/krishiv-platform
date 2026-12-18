-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv authors
-- The shapes of identity, access and tenancy (SH1-1): the phase-1 tables.md` section 5 (`workspace_settings`,
-- tenancy.md section 5, is the next migration). Tables only; the handlers come with ID1-x. Not here: `access_requests`
-- (phase 2), `principals.managed_by` and `home_workspace` (the managed service principal, phase 3),
-- `certificate_revocations` and `workspace_certificates` (`router.md` section 8's, with the router's task).
--
-- Every table goes through `tenancy_apply`; every foreign key carries the tenancy columns. A column that names who did
-- something (`added_by`, `granted_by`, `invited_by`, `set_by`) has no key: the audit record is the history, and the
-- actor may be the platform's own principal. Secrets are stored as their SHA-256 (sessions, tokens, invitations) or
-- their argon2 hash (credentials), never in clear.
--
-- The cross-organization role (with no holder set it only reads) reads the five tables that hold a secret or its
-- hash through a column list only (`xorg_select`): the tenancy columns, the row's id, its principal and, where the
-- row expires, `expires_at` and `used_at`; never `secret`, `parameters`, `hash`, `prefix`, `client_id` or
-- `client_secret_ref`. None of these tables gives it a write: no spec row has a loop that deletes their rows
-- (sign-out, deactivation and enrolment delete them in the organization's own transaction), so the loop that one
-- day removes expired rows adds its `xorg_writes` in its own migration, with its spec row. Every other table keeps
-- the default.
SET lock_timeout = '5s';

-- People, service principals, teams and agents: one table. The API's text ids carry a prefix per kind; the row's id
-- is the UUID.
CREATE TABLE principals (
    org_id uuid NOT NULL REFERENCES organizations (id),
    id uuid NOT NULL,
    kind text NOT NULL CHECK (kind IN ('person', 'service', 'team', 'agent')),
    name text NOT NULL,
    name_key text NOT NULL,
    -- A person's address as typed, and its lower case, which the one-address rule compares (section 2 rule 3, D 6).
    email text,
    email_key text,
    state text NOT NULL DEFAULT 'active' CHECK (state IN ('pending', 'active', 'deactivated')),
    -- The end of the enrolment window a one-use code opened (section 6a rule 1); null outside one.
    enrol_until timestamptz,
    -- The console's theme, the person's own (`PATCH /api/v1/me`).
    theme text NOT NULL DEFAULT 'system' CHECK (theme IN ('system', 'light', 'dark')),
    created_at timestamptz NOT NULL DEFAULT now(),
    version bigint NOT NULL DEFAULT 1,
    PRIMARY KEY (org_id, id),
    CHECK ((kind = 'person') = (email_key IS NOT NULL)),
    CHECK ((email IS NULL) = (email_key IS NULL)),
    -- Only a person is added before their first sign-in, and only a person enrols a second step.
    CHECK (kind = 'person' OR (state <> 'pending' AND enrol_until IS NULL))
);
-- One address is one person's among the people who are not deactivated (D 6); the handler answers `409` first.
CREATE UNIQUE INDEX principals_live_email ON principals (org_id, email_key)
    WHERE kind = 'person' AND state <> 'deactivated';
SELECT tenancy_apply('principals', 'organization');

-- A team's members (X4). The team is a principal of kind `team`; the handler checks the kinds. A team is never its
-- own member.
CREATE TABLE team_members (
    org_id uuid NOT NULL,
    team_id uuid NOT NULL,
    principal_id uuid NOT NULL,
    added_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (org_id, team_id, principal_id),
    CHECK (team_id <> principal_id),
    FOREIGN KEY (org_id, team_id) REFERENCES principals (org_id, id),
    FOREIGN KEY (org_id, principal_id) REFERENCES principals (org_id, id)
);
SELECT tenancy_apply('team_members', 'organization');

-- Workspace membership (X1: only an admin adds). Ending a membership deletes the row (F 23).
CREATE TABLE workspace_members (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    principal_id uuid NOT NULL,
    added_by uuid NOT NULL,
    added_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (org_id, workspace_id, principal_id),
    FOREIGN KEY (org_id, workspace_id) REFERENCES workspaces (org_id, id),
    FOREIGN KEY (org_id, principal_id) REFERENCES principals (org_id, id)
);
SELECT tenancy_apply('workspace_members', 'workspace');

-- Credentials: a password's argon2 hash, a passkey's public key, a one-time code's secret, a recovery code's hash.
CREATE TABLE credentials (
    org_id uuid NOT NULL,
    id uuid NOT NULL,
    principal_id uuid NOT NULL,
    kind text NOT NULL CHECK (kind IN ('password', 'passkey', 'totp', 'recovery')),
    -- The hash, or a passkey's public key.
    secret bytea NOT NULL,
    -- A passkey's WebAuthn credential id, and only a passkey's: registration refuses an id already registered and a
    -- sign-in without a user name finds the person by it, so it is a column with a unique index, not a JSON field.
    credential_id bytea CHECK (octet_length(credential_id) BETWEEN 1 AND 1023),
    -- The hash's parameters, a passkey's counter, as JSON.
    parameters jsonb NOT NULL DEFAULT '{}',
    name text,
    created_at timestamptz NOT NULL DEFAULT now(),
    last_used_at timestamptz,
    PRIMARY KEY (org_id, id),
    FOREIGN KEY (org_id, principal_id) REFERENCES principals (org_id, id),
    CHECK ((kind = 'passkey') = (credential_id IS NOT NULL))
);
CREATE UNIQUE INDEX credentials_passkey_id ON credentials (org_id, credential_id);
-- One password and one one-time-code seed per principal: two racing "set password" calls cannot leave the old one
-- alive beside the new.
CREATE UNIQUE INDEX credentials_one_of_kind ON credentials (org_id, principal_id, kind)
    WHERE kind IN ('password', 'totp');
CREATE INDEX credentials_principal ON credentials (org_id, principal_id);
SELECT tenancy_apply('credentials', 'organization', xorg_select => ARRAY['org_id', 'id', 'principal_id', 'kind']);

-- The organization's OIDC providers. The client secret is a reference into the secrets store.
CREATE TABLE oidc_providers (
    org_id uuid NOT NULL,
    id uuid NOT NULL,
    name text NOT NULL,
    issuer text NOT NULL,
    client_id text NOT NULL,
    client_secret_ref text NOT NULL,
    -- Marked by an organization admin: the provider owns its email domains (section 2 rule 3).
    owns_email_domains boolean NOT NULL DEFAULT false,
    enabled boolean NOT NULL DEFAULT true,
    created_at timestamptz NOT NULL DEFAULT now(),
    version bigint NOT NULL DEFAULT 1,
    PRIMARY KEY (org_id, id)
);
-- One provider per issuer: `oidc_subjects` is keyed by the issuer, so two rows of one issuer would leave open which
-- one's `owns_email_domains` and `enabled` rule.
CREATE UNIQUE INDEX oidc_providers_issuer ON oidc_providers (org_id, issuer);
SELECT tenancy_apply('oidc_providers', 'organization', xorg_select => ARRAY['org_id', 'id']);

-- A person is keyed by issuer and subject, never by email (TM2, F 19). Keyed by the issuer, not the provider row, so
-- a provider deleted and made again keeps its people.
CREATE TABLE oidc_subjects (
    org_id uuid NOT NULL,
    issuer text NOT NULL,
    subject text NOT NULL,
    principal_id uuid NOT NULL,
    bound_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (org_id, issuer, subject),
    FOREIGN KEY (org_id, principal_id) REFERENCES principals (org_id, id)
);
SELECT tenancy_apply('oidc_subjects', 'organization');

-- Console sessions (section 3): the cookie's SHA-256; `enrol` is the restricted stage of section 6a.
CREATE TABLE sessions (
    org_id uuid NOT NULL,
    id uuid NOT NULL,
    hash bytea NOT NULL,
    principal_id uuid NOT NULL,
    stage text NOT NULL DEFAULT 'full' CHECK (stage IN ('enrol', 'full')),
    created_at timestamptz NOT NULL DEFAULT now(),
    last_seen_at timestamptz NOT NULL DEFAULT now(),
    expires_at timestamptz NOT NULL,
    client text,
    address text,
    PRIMARY KEY (org_id, id),
    FOREIGN KEY (org_id, principal_id) REFERENCES principals (org_id, id)
);
CREATE UNIQUE INDEX sessions_hash ON sessions (org_id, hash);
-- "Sign out everywhere" and a deactivation end a principal's sessions by this.
CREATE INDEX sessions_principal ON sessions (org_id, principal_id);
SELECT tenancy_apply('sessions', 'organization', xorg_select => ARRAY['org_id', 'id', 'principal_id', 'expires_at']);

-- Personal, service and CLI tokens (section 3): the secret's SHA-256 and the prefix shown in lists.
CREATE TABLE api_tokens (
    org_id uuid NOT NULL,
    id uuid NOT NULL,
    hash bytea NOT NULL,
    prefix text NOT NULL,
    kind text NOT NULL CHECK (kind IN ('personal', 'service', 'cli')),
    principal_id uuid NOT NULL,
    name text NOT NULL,
    -- A cap on the holder's grants, never wider (section 3): `read` (GETs and read-only statements), `run` (and
    -- starting job runs), `write` (all the holder may).
    scope text NOT NULL DEFAULT 'read' CHECK (scope IN ('read', 'run', 'write')),
    -- Null only for a service token an admin made without end (section 3).
    expires_at timestamptz,
    last_used_at timestamptz,
    -- The last caller's `User-Agent`, cut to 200 characters.
    last_used_client text CHECK (char_length(last_used_client) <= 200),
    -- The workspaces it is limited to; null: every workspace of the principal. An empty array is refused, so
    -- "every workspace" has one encoding (the API's empty list is stored as null); so is a null element.
    workspace_ids uuid[] CHECK (
        workspace_ids IS NULL
        OR (cardinality(workspace_ids) > 0 AND array_position(workspace_ids, NULL) IS NULL)
    ),
    created_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (org_id, id),
    FOREIGN KEY (org_id, principal_id) REFERENCES principals (org_id, id),
    CHECK (kind = 'service' OR expires_at IS NOT NULL)
);
CREATE UNIQUE INDEX api_tokens_hash ON api_tokens (org_id, hash);
CREATE INDEX api_tokens_principal ON api_tokens (org_id, principal_id);
SELECT tenancy_apply('api_tokens', 'organization', xorg_select => ARRAY['org_id', 'id', 'principal_id', 'expires_at']);

-- Grants on workspace objects (X6). `kind` is the object kind for `CREATE` and the empty string for every other verb
-- (F 23: a null would let duplicates past the unique index). The grantee is keyed to `principals`, not to
-- `workspace_members`: membership is a person's only (section 4 rule 4), and a service principal or a team holds a
-- grant here with no membership row. So ending a person's membership does not cascade: its handler deletes the
-- person's `grants` and `role_bindings` rows in that workspace in the same transaction as the `workspace_members`
-- row (and raises the permission version, `membership.ended`).
CREATE TABLE grants (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    id uuid NOT NULL,
    object_type text NOT NULL,
    object_id text NOT NULL CHECK (octet_length(object_id) <= 1100),
    verb text NOT NULL,
    kind text NOT NULL,
    grantee_id uuid NOT NULL,
    granted_by uuid NOT NULL,
    granted_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (org_id, workspace_id, id),
    FOREIGN KEY (org_id, workspace_id) REFERENCES workspaces (org_id, id),
    FOREIGN KEY (org_id, grantee_id) REFERENCES principals (org_id, id),
    CHECK ((verb = 'CREATE') = (kind <> ''))
);
CREATE UNIQUE INDEX grants_one ON grants (org_id, workspace_id, object_type, object_id, verb, kind, grantee_id);
SELECT tenancy_apply('grants', 'workspace');

-- Grants on organization objects (a team, a service principal): the same columns (F 3).
CREATE TABLE org_grants (
    org_id uuid NOT NULL,
    id uuid NOT NULL,
    object_type text NOT NULL,
    object_id text NOT NULL CHECK (octet_length(object_id) <= 1100),
    verb text NOT NULL,
    kind text NOT NULL,
    grantee_id uuid NOT NULL,
    granted_by uuid NOT NULL,
    granted_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (org_id, id),
    FOREIGN KEY (org_id, grantee_id) REFERENCES principals (org_id, id),
    CHECK ((verb = 'CREATE') = (kind <> ''))
);
CREATE UNIQUE INDEX org_grants_one ON org_grants (org_id, object_type, object_id, verb, kind, grantee_id);
SELECT tenancy_apply('org_grants', 'organization');

-- `grant_write`'s lock row per object (section 6a): an object with no row reads as version 0.
CREATE TABLE grant_versions (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    object_type text NOT NULL,
    object_id text NOT NULL CHECK (octet_length(object_id) <= 1100),
    version bigint NOT NULL DEFAULT 0 CHECK (version >= 0),
    PRIMARY KEY (org_id, workspace_id, object_type, object_id),
    FOREIGN KEY (org_id, workspace_id) REFERENCES workspaces (org_id, id)
);
SELECT tenancy_apply('grant_versions', 'workspace');

-- Roles in a workspace (access model section 6). Keyed to `principals`, not `workspace_members`, for the reason given
-- at `grants`: a team or a service principal may hold a role with no membership row; the membership-end handler
-- deletes a person's bindings here in the same transaction.
CREATE TABLE role_bindings (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    principal_id uuid NOT NULL,
    role text NOT NULL CHECK (role IN ('viewer', 'operator', 'admin')),
    bound_by uuid NOT NULL,
    bound_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (org_id, workspace_id, principal_id, role),
    FOREIGN KEY (org_id, workspace_id) REFERENCES workspaces (org_id, id),
    FOREIGN KEY (org_id, principal_id) REFERENCES principals (org_id, id)
);
SELECT tenancy_apply('role_bindings', 'workspace');

-- Roles in the organization (F 20).
CREATE TABLE org_role_bindings (
    org_id uuid NOT NULL,
    principal_id uuid NOT NULL,
    role text NOT NULL CHECK (role IN ('org_admin')),
    bound_by uuid NOT NULL,
    bound_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (org_id, principal_id, role),
    FOREIGN KEY (org_id, principal_id) REFERENCES principals (org_id, id)
);
SELECT tenancy_apply('org_role_bindings', 'organization');

-- A person's own switches in one workspace. The key is a member's: ending the membership deletes the rows with it.
CREATE TABLE member_preferences (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    principal_id uuid NOT NULL,
    key text NOT NULL,
    value jsonb NOT NULL CHECK (octet_length(value::text) <= 4096),
    set_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (org_id, workspace_id, principal_id, key),
    FOREIGN KEY (org_id, workspace_id, principal_id)
        REFERENCES workspace_members (org_id, workspace_id, principal_id) ON DELETE CASCADE
);
SELECT tenancy_apply('member_preferences', 'workspace');

-- Invitations and resets (section 6a): the code's SHA-256; one live (unused) row per person.
CREATE TABLE invitations (
    org_id uuid NOT NULL,
    hash bytea NOT NULL,
    kind text NOT NULL CHECK (kind IN ('invite', 'reset')),
    principal_id uuid NOT NULL,
    invited_by uuid NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    expires_at timestamptz NOT NULL,
    used_at timestamptz,
    PRIMARY KEY (org_id, hash),
    FOREIGN KEY (org_id, principal_id) REFERENCES principals (org_id, id)
);
CREATE UNIQUE INDEX invitations_live ON invitations (org_id, principal_id) WHERE used_at IS NULL;
SELECT tenancy_apply('invitations', 'organization', xorg_select => ARRAY['org_id', 'principal_id', 'expires_at', 'used_at']);

-- The organization's settings, one row a setting (`sign_in.methods`, section 6a rule 3).
CREATE TABLE org_settings (
    org_id uuid NOT NULL REFERENCES organizations (id),
    key text NOT NULL,
    value text NOT NULL,
    version bigint NOT NULL DEFAULT 1,
    set_by uuid,
    set_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (org_id, key)
);
SELECT tenancy_apply('org_settings', 'organization');

-- The MCP token's `jti` record (section 3, AM-T4a); removed at expiry, the audit record `mcp_token.issue` stays.
CREATE TABLE mcp_token_ids (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    jti text NOT NULL,
    principal_id uuid NOT NULL,
    client_id text NOT NULL,
    issued_at timestamptz NOT NULL DEFAULT now(),
    expires_at timestamptz NOT NULL,
    PRIMARY KEY (org_id, workspace_id, jti),
    FOREIGN KEY (org_id, workspace_id) REFERENCES workspaces (org_id, id),
    FOREIGN KEY (org_id, principal_id) REFERENCES principals (org_id, id)
);
SELECT tenancy_apply('mcp_token_ids', 'workspace');
