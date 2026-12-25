-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
-- CR1-6: storage credentials and external locations (the catalog design, sections 2.3 and 5.6). A storage credential
-- says which cloud identity reaches a customer's storage, and holds no key. An external location is a folder of that
-- storage, with the credential that reaches it. Both belong to a workspace, beside its catalogs.
SET lock_timeout = '5s';

CREATE TABLE storage_credentials (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    id uuid NOT NULL,
    name text NOT NULL,
    name_key text NOT NULL,
    -- Open text with no CHECK of its values: another cloud is a change of the platform, not a migration.
    cloud text NOT NULL CHECK (cloud <> ''),
    -- What the cloud calls the identity (an AWS role's ARN): never a key.
    identity jsonb NOT NULL CHECK (jsonb_typeof(identity) = 'object'),
    owner_id uuid NOT NULL,
    created_by uuid NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    version bigint NOT NULL DEFAULT 1 CHECK (version > 0),
    PRIMARY KEY (org_id, workspace_id, id),
    UNIQUE (org_id, workspace_id, name_key),
    FOREIGN KEY (org_id, workspace_id) REFERENCES workspaces (org_id, id),
    FOREIGN KEY (org_id, owner_id) REFERENCES principals (org_id, id),
    CHECK (name <> '' AND name_key <> '')
);
SELECT tenancy_apply('storage_credentials', 'workspace');

CREATE TABLE external_locations (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    id uuid NOT NULL,
    name text NOT NULL,
    name_key text NOT NULL,
    -- As the platform writes an address: no dot segments, no doubled or closing slash. No two locations of a workspace
    -- overlap; the platform checks that under the workspace's permission lock, and the key below refuses equal ones.
    url text NOT NULL CHECK (url <> ''),
    credential_id uuid NOT NULL,
    read_only boolean NOT NULL DEFAULT false,
    owner_id uuid NOT NULL,
    created_by uuid NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    version bigint NOT NULL DEFAULT 1 CHECK (version > 0),
    PRIMARY KEY (org_id, workspace_id, id),
    UNIQUE (org_id, workspace_id, name_key),
    UNIQUE (org_id, workspace_id, url),
    FOREIGN KEY (org_id, workspace_id) REFERENCES workspaces (org_id, id),
    FOREIGN KEY (org_id, workspace_id, credential_id) REFERENCES storage_credentials (org_id, workspace_id, id),
    FOREIGN KEY (org_id, owner_id) REFERENCES principals (org_id, id),
    CHECK (name <> '' AND name_key <> '')
);
CREATE INDEX external_locations_credential ON external_locations (org_id, workspace_id, credential_id);
SELECT tenancy_apply('external_locations', 'workspace');
