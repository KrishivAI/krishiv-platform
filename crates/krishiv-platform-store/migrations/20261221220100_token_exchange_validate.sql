-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
-- Validates the checks and the foreign key 20261221220000 added NOT VALID. VALIDATE CONSTRAINT takes a SHARE UPDATE
-- EXCLUSIVE lock (and a ROW SHARE lock on `trust_rules` for the foreign key), so the scans run while the previous
-- version reads and writes.
SET lock_timeout = '5s';

ALTER TABLE api_tokens VALIDATE CONSTRAINT api_tokens_kind_check;
ALTER TABLE api_tokens VALIDATE CONSTRAINT api_tokens_rule_kind;
ALTER TABLE api_tokens VALIDATE CONSTRAINT api_tokens_rule;
ALTER TABLE principals VALIDATE CONSTRAINT principals_reactivated_service;
