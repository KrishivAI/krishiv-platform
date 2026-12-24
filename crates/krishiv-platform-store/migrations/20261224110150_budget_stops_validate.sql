-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
--
-- Validates the check 20261224110100 added NOT VALID. VALIDATE CONSTRAINT takes a SHARE UPDATE EXCLUSIVE lock, so the
-- diagnoses are read and written while it runs.

SET lock_timeout = '5s';

ALTER TABLE query_diagnoses VALIDATE CONSTRAINT query_diagnoses_cause_check;
