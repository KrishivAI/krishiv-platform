-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
--
-- Validates the check 20261224010000 added NOT VALID. VALIDATE CONSTRAINT takes a SHARE UPDATE EXCLUSIVE lock, so the
-- records are read and written while it runs.

SET lock_timeout = '5s';

ALTER TABLE query_history VALIDATE CONSTRAINT query_history_reported_by_check;
