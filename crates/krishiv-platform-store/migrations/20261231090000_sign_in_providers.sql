-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
-- The providers of sign-in methods that an extension adds, beside `oidc_providers`, and one view of all the providers
-- that people can sign in through.
SET lock_timeout = '5s';

CREATE TABLE sign_in_providers (
    org_id uuid NOT NULL,
    id uuid NOT NULL,
    -- The method's name in the program. OIDC has its own table, and `https:` begins the issuers of OIDC.
    method text NOT NULL
        CHECK (method ~ '^[a-z][a-z0-9_]{0,30}$' AND method NOT IN ('oidc', 'http', 'https')),
    issuer text NOT NULL,
    name text NOT NULL,
    -- Marked by an organization admin: the provider owns its email domains, as in `oidc_providers`.
    owns_email_domains boolean NOT NULL DEFAULT false,
    enabled boolean NOT NULL DEFAULT true,
    created_at timestamptz NOT NULL DEFAULT now(),
    version bigint NOT NULL DEFAULT 1,
    PRIMARY KEY (org_id, id)
);
-- One provider per issuer of a method, for the reason `oidc_providers_issuer` has.
CREATE UNIQUE INDEX sign_in_providers_issuer ON sign_in_providers (org_id, method, issuer);
SELECT tenancy_apply('sign_in_providers', 'organization', xorg_select => ARRAY['org_id', 'id']);

-- `oidc_subjects.issuer` now holds the issuer of these providers too, which the cross-organization role must not read, so
-- of that table it keeps what tells whether a person is bound; no loop reads more.
REVOKE SELECT ON oidc_subjects FROM krishiv_platform_xorg;
GRANT SELECT (org_id, principal_id) ON oidc_subjects TO krishiv_platform_xorg;

-- The providers that are a way in now. `subject_issuer` is the issuer in `oidc_subjects`: of OIDC the issuer itself, of
-- another method `<method>:<issuer>`. A provider whose method this program does not have is left out: the program names
-- its methods in `krishiv.sign_in_methods`, and without that setting there are none.
CREATE VIEW enabled_sign_in_providers WITH (security_invoker = true) AS
SELECT org_id, id, 'oidc'::text AS method, issuer AS subject_issuer, name
FROM oidc_providers WHERE enabled
UNION ALL
SELECT org_id, id, method, method || ':' || issuer, name
FROM sign_in_providers
WHERE enabled AND method = ANY (string_to_array(current_setting('krishiv.sign_in_methods', true), ','));
GRANT SELECT ON enabled_sign_in_providers TO krishiv_platform_app;
