-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
--
-- Validates the checks 20261227212400 added NOT VALID. VALIDATE CONSTRAINT takes a SHARE UPDATE EXCLUSIVE lock, so the
-- diagnoses and statements are read and written while it runs.

SET lock_timeout = '5s';

ALTER TABLE query_diagnoses VALIDATE CONSTRAINT query_diagnoses_cause_check;
ALTER TABLE console_statements
    VALIDATE CONSTRAINT console_statements_cancel_reason_check,
    VALIDATE CONSTRAINT console_statements_cancel_detail_check,
    VALIDATE CONSTRAINT console_statements_cancel_mark;
