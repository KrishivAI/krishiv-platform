-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI

-- A pipeline may change its owner, and nothing is to use the rights of a new owner who has not agreed.
SET lock_timeout = '5s';

-- The pipeline's owner when the run was asked for. NULL: a run of a server that did not write it.
ALTER TABLE updates ADD COLUMN owner_principal uuid;

-- It got another owner before its first deploy: a deploy by anybody else leaves it waiting for that owner.
ALTER TABLE pipelines ADD COLUMN owner_unasked boolean NOT NULL DEFAULT false;
