-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
-- `compute_members.admin_trust`: which of `platformd`'s program certificates the member's engine takes on its admin
-- service, from the settings it was started with. Null: a member from before the manager certificate, which takes the
-- statements certificate only. `both`: the statements and the manager certificate. `manager`: the manager one only.
--
-- Written in the member row's INSERT and never changed: an engine keeps its settings for its life. No role is granted
-- UPDATE of it.
SET lock_timeout = '5s';

ALTER TABLE compute_members ADD COLUMN admin_trust text CHECK (admin_trust IN ('both', 'manager'));
