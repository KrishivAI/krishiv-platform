-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
-- CT-T6s: the secrets' store (its design note; TA1.14). Three key levels: a root outside the database wraps
-- `org_keys`, an organization key wraps each
-- `secret_versions` row's data key, the data key encrypts the value. Every ciphertext's associated data names the
-- row it belongs to (section 4), so a row moved, swapped or edited does not decrypt. Nothing here holds a plain key
-- or value. The catalog's `secrets` kind table comes here too: `secret_versions` hangs on it.
SET lock_timeout = '5s';

-- The install's id the associated data of organization keys and root checks name (section 3, review nit 4): a row
-- of the database, not of the process, so a restore into a new install keeps it and every organization key opens.
INSERT INTO install_settings (key, value, set_by)
VALUES ('secrets.install_id', gen_random_uuid()::text, 'migration')
ON CONFLICT (key) DO NOTHING;

-- Secrets (catalog section 5.5): the object's kind table. `host` is the current version's, copied for listing;
-- the resolve reads the version's own `kind` and `host` (finding 12). Values live in `secret_versions`, never here.
CREATE TABLE secrets (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    object_id uuid NOT NULL,
    kind text NOT NULL DEFAULT 'secret' CHECK (kind = 'secret'),
    secret_kind text NOT NULL CHECK (secret_kind IN ('generic', 'git_credential')),
    host text,
    current_version bigint NOT NULL CHECK (current_version >= 1),
    rotated_at timestamptz,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    created_by uuid NOT NULL,
    version bigint NOT NULL DEFAULT 1,
    PRIMARY KEY (org_id, workspace_id, object_id),
    FOREIGN KEY (org_id, workspace_id, object_id, kind) REFERENCES objects (org_id, workspace_id, id, kind)
        ON DELETE CASCADE,
    CHECK ((secret_kind = 'git_credential') = (host IS NOT NULL))
);
SELECT tenancy_apply('secrets', 'workspace');

-- Organization keys (section 2, 5, 7.2): one `active` version per organization; `wrapped` is the root's opaque
-- output (finding 1), NULL once `retired`. `wraps` counts the data keys wrapped under the version, in the wrap's own
-- transaction (section 5); a write rotates first at 2^30. `seals` counts those of `seal` (section 4): their blobs are in
-- callers' tables, which the retire step cannot see, so a version with seals is never retired.
CREATE TABLE org_keys (
    -- An organization's purge removes its keys with it: nothing else deletes a key.
    org_id uuid NOT NULL REFERENCES organizations (id) ON DELETE CASCADE,
    version integer NOT NULL CHECK (version >= 1),
    state text NOT NULL CHECK (state IN ('active', 'retiring', 'retired')),
    root_key_ref text NOT NULL CHECK (root_key_ref <> ''),
    -- The root's output: at least a nonce and a tag (12 + 16 bytes) around the key.
    wrapped bytea CHECK (octet_length(wrapped) >= 28),
    wraps bigint NOT NULL DEFAULT 0 CHECK (wraps >= 0),
    seals bigint NOT NULL DEFAULT 0 CHECK (seals >= 0 AND seals <= wraps),
    format smallint NOT NULL DEFAULT 1 CHECK (format = 1),
    created_at timestamptz NOT NULL DEFAULT now(),
    retiring_at timestamptz,
    retired_at timestamptz,
    PRIMARY KEY (org_id, version),
    CHECK ((state = 'retired') = (wrapped IS NULL)),
    CHECK ((state = 'active') = (retiring_at IS NULL)),
    CHECK ((state = 'retired') = (retired_at IS NOT NULL))
);
CREATE UNIQUE INDEX org_keys_one_active ON org_keys (org_id) WHERE state = 'active';
-- The cross-organization role reads the whole row (the rotation housekeeping reads `wrapped` to open the old key);
-- its writes are the column grants below, so no write is passed here.
SELECT tenancy_apply('org_keys', 'organization', 'org_id', ARRAY['table'], NULL);
-- The application role makes a key (an organization's first) and counts the wraps and seals in its own writes'
-- transactions; it never changes a key's bytes, state or root, nor deletes one.
REVOKE UPDATE, DELETE ON org_keys FROM krishiv_platform_app;
GRANT UPDATE (wraps, seals) ON org_keys TO krishiv_platform_app;

-- Secret versions (section 3): a version's value and its binding (`kind`, `host`, written with the value and read
-- with it). Older versions are deleted in the rotate's own transaction (Q1). The nonces and the wrapped data key
-- have fixed lengths; the ciphertext is the value's length plus the 16-byte tag, the value at most 64 KiB.
CREATE TABLE secret_versions (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    secret_id uuid NOT NULL,
    version bigint NOT NULL CHECK (version >= 1),
    kind text NOT NULL CHECK (kind IN ('generic', 'git_credential')),
    host text,
    org_key_version integer NOT NULL,
    dk_nonce bytea NOT NULL CHECK (octet_length(dk_nonce) = 12),
    dk bytea NOT NULL CHECK (octet_length(dk) = 48),
    value_nonce bytea NOT NULL CHECK (octet_length(value_nonce) = 12),
    -- A value is never empty: at least one byte and the tag.
    ct bytea NOT NULL CHECK (octet_length(ct) BETWEEN 17 AND 65536 + 16),
    format smallint NOT NULL DEFAULT 1 CHECK (format = 1),
    created_at timestamptz NOT NULL DEFAULT now(),
    created_by uuid NOT NULL,
    PRIMARY KEY (org_id, workspace_id, secret_id, version),
    FOREIGN KEY (org_id, workspace_id, secret_id) REFERENCES secrets (org_id, workspace_id, object_id)
        ON DELETE CASCADE,
    FOREIGN KEY (org_id, org_key_version) REFERENCES org_keys (org_id, version),
    CHECK ((kind = 'git_credential') = (host IS NOT NULL))
);
-- The retire step's check (section 5 rule 2) and the rewrap batch read rows by organization key version.
CREATE INDEX secret_versions_org_key ON secret_versions (org_id, org_key_version);
-- The cross-organization role reads the key columns and the wrapped data key (`dk`, which only the organization key
-- opens: the rewrap batch rewraps it), never the value (`ct`, `value_nonce`); it deletes versions (the purge).
SELECT tenancy_apply('secret_versions', 'workspace', 'org_id',
                     ARRAY['org_id', 'workspace_id', 'secret_id', 'version', 'org_key_version', 'dk_nonce', 'dk'],
                     ARRAY['DELETE']);

-- The rotation housekeeping's writes (section 5, 7.2), each under the holder's settings: a rotation (`retiring`, then
-- the new version's row), the wrap counter and the retire step; a root rotation's new `root_key_ref` and `wrapped`
-- (section 7.1); a rewrap batch's new wraps of the data keys.
GRANT INSERT, UPDATE (state, wraps, seals, wrapped, root_key_ref, retiring_at, retired_at) ON org_keys TO krishiv_platform_xorg;
GRANT UPDATE (org_key_version, dk_nonce, dk) ON secret_versions TO krishiv_platform_xorg;

-- Root key checks (section 3, finding 3): one row per install-level root ref, a wrap of a fixed label bound to the
-- install and the ref. `platformd` refuses to start (`KRISHIV_ROOT_KEY_MISMATCH`) when the configured root does not
-- open it. Per-organization roots have no row. An install table: no tenancy.
CREATE TABLE root_key_checks (
    root_key_ref text PRIMARY KEY CHECK (root_key_ref <> ''),
    wrapped bytea NOT NULL CHECK (octet_length(wrapped) >= 28),
    created_at timestamptz NOT NULL DEFAULT now()
);
GRANT SELECT ON root_key_checks TO krishiv_platform_app;
GRANT SELECT, INSERT, DELETE ON root_key_checks TO krishiv_platform_xorg;
