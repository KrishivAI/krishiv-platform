-- no-transaction
-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
-- The tokens of one consent: what a deleted consent deletes with it. Tokens that came from no consent are left out.
--
-- Built CONCURRENTLY so writes to `mcp_token_ids` go on during the build; that cannot run in a transaction, so this file
-- is `-- no-transaction` (sqlx's marker, which must be its first line) and holds this one statement. A build that fails
-- leaves an INVALID index of this name, and the rerun then refuses with "already exists" rather than accept it:
-- `DROP INDEX CONCURRENTLY mcp_token_ids_consent` and migrate again.
CREATE INDEX CONCURRENTLY mcp_token_ids_consent
    ON mcp_token_ids (org_id, workspace_id, consent_id) WHERE consent_id IS NOT NULL;
