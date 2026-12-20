-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
-- Validates the foreign key 20261219153000 added NOT VALID. VALIDATE CONSTRAINT takes a SHARE UPDATE EXCLUSIVE lock, so
-- the scan runs while the previous version reads and writes.
SET lock_timeout = '5s';

ALTER TABLE mcp_token_ids VALIDATE CONSTRAINT mcp_token_ids_consent_fkey;
