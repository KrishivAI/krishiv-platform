-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
-- Token exchange for service principals (RFC 8693): the trust rules, the exchange tokens they issue, and the time of a
-- service principal's last reactivation. Also the sweep of ended API tokens: every exchange is a row of `api_tokens`,
-- and nothing removed an ended row before.
SET lock_timeout = '5s';

-- What a subject token from an outside issuer must show to be exchanged for a token of one service principal. A rule
-- is made and deleted, never edited. `claims` is an object of name and value strings, all of which must match
-- exactly; which names a provider allows is checked by the API, not here.
CREATE TABLE trust_rules (
    org_id uuid NOT NULL,
    id uuid NOT NULL,
    principal_id uuid NOT NULL,
    provider text NOT NULL CHECK (provider IN ('github', 'gitlab', 'kubernetes')),
    issuer text NOT NULL CHECK (char_length(issuer) BETWEEN 1 AND 500),
    claims jsonb NOT NULL CHECK (jsonb_typeof(claims) = 'object'),
    -- A cluster's public key set, pasted; only for `kubernetes`.
    keys jsonb CHECK (keys IS NULL OR (provider = 'kubernetes' AND jsonb_typeof(keys) = 'object')),
    -- The most an issued token may have, as a service token's.
    scope text NOT NULL DEFAULT 'read' CHECK (scope IN ('read', 'run', 'write')),
    workspace_ids uuid[] CHECK (
        workspace_ids IS NULL
        OR (cardinality(workspace_ids) > 0 AND array_position(workspace_ids, NULL) IS NULL)
    ),
    token_minutes integer NOT NULL DEFAULT 15 CHECK (token_minutes BETWEEN 5 AND 60),
    -- Null only for a rule an admin made without end.
    expires_at timestamptz,
    -- Who made it (a person or service principal id, kept after they are deleted), when, and when an exchange last
    -- matched it.
    created_by uuid NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    last_used_at timestamptz,
    PRIMARY KEY (org_id, id),
    -- What an exchange token's row points at: a token is never of another principal than its rule.
    UNIQUE (org_id, id, principal_id),
    FOREIGN KEY (org_id, principal_id) REFERENCES principals (org_id, id)
);
CREATE INDEX trust_rules_principal ON trust_rules (org_id, principal_id);
SELECT tenancy_apply('trust_rules', 'organization');

-- An exchange token is a row of `api_tokens` with its rule; deleting the rule deletes its tokens. It always ends (the
-- existing check: only a service token may have no end).
ALTER TABLE api_tokens DROP CONSTRAINT api_tokens_kind_check;
ALTER TABLE api_tokens ADD CONSTRAINT api_tokens_kind_check
    CHECK (kind IN ('personal', 'service', 'cli', 'exchange'));
ALTER TABLE api_tokens ADD COLUMN rule_id uuid;
ALTER TABLE api_tokens ADD CONSTRAINT api_tokens_rule_kind CHECK ((kind = 'exchange') = (rule_id IS NOT NULL));
ALTER TABLE api_tokens ADD CONSTRAINT api_tokens_rule
    FOREIGN KEY (org_id, rule_id, principal_id) REFERENCES trust_rules (org_id, id, principal_id) ON DELETE CASCADE;
CREATE INDEX api_tokens_rule ON api_tokens (org_id, rule_id) WHERE rule_id IS NOT NULL;

-- When a service principal was last made active again: a subject token issued before it is refused, so that a
-- deactivation is not undone by a token stolen before it.
ALTER TABLE principals ADD COLUMN reactivated_at timestamptz;
ALTER TABLE principals ADD CONSTRAINT principals_reactivated_service
    CHECK (kind = 'service' OR reactivated_at IS NULL);

-- Housekeeping's sweep of ended tokens (`store.sign_in_expired`), one organization at a time under its settings,
-- through the table's `tenancy` policy. A token without end is never swept.
GRANT DELETE ON api_tokens TO krishiv_platform_xorg;
CREATE INDEX api_tokens_expires ON api_tokens (expires_at) WHERE expires_at IS NOT NULL;
