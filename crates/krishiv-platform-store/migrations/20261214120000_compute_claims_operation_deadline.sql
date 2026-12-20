-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
-- Until when the claim row's `:start` operation waits for a
-- start slot. It is not the queue entry's deadline: a wake that shares the entry may keep it longer. A pass reads it
-- with its snapshot; only the workspace's own role writes it.
SET lock_timeout = '5s';

ALTER TABLE compute_claims ADD COLUMN operation_deadline timestamptz;
