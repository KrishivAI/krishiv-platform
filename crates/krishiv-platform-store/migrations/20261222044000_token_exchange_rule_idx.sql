-- no-transaction
-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
-- The exchange tokens of a trust rule: what deleting the rule deletes (its foreign key's `ON DELETE CASCADE`).
--
-- Built CONCURRENTLY so writes to `api_tokens` go on during the build; that cannot run in a transaction, so this file
-- is `-- no-transaction` (sqlx's marker, which must be its first line) and holds this one statement. A build that
-- fails leaves an INVALID index of this name, and the rerun then refuses with "already exists" rather than accept it:
-- `DROP INDEX CONCURRENTLY api_tokens_rule` and migrate again.
CREATE INDEX CONCURRENTLY api_tokens_rule
    ON api_tokens (org_id, rule_id)
    WHERE rule_id IS NOT NULL;
