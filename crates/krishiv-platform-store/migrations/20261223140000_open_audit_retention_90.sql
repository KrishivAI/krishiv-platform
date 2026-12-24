-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
-- The open edition keeps audit records 90 days where no period is set (an organization's or workspace's period
-- still takes its place), and a legal hold keeps everything, as before.
SET lock_timeout = '5s';

UPDATE records_retention_defaults SET days = 90 WHERE plan = 'open' AND class = 'audit';
