-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
-- Validates the constraints that 20261229150100_pipelines_checks.sql added NOT VALID. VALIDATE CONSTRAINT takes a SHARE
-- UPDATE EXCLUSIVE lock, so the scans run while the previous version reads and writes.
SET lock_timeout = '5s';

ALTER TABLE console_statements VALIDATE CONSTRAINT console_statements_origin_check;
ALTER TABLE console_statements VALIDATE CONSTRAINT console_statements_mcp_reads;
ALTER TABLE console_statements VALIDATE CONSTRAINT console_statements_not_started;
