-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv authors
-- T8 RT2-c: the resource-group document a member holds.
--
-- `groups_version` is the SHA-256 of the group document the platform last wrote to the member
-- (`krishiv_platform_computes::resource_groups::version`), written by the reconcile loop after the member answered
-- it. Null means "not known": a new member, or one that replaced another, so the loop writes the compute's document
-- and stamps it.
SET lock_timeout = '5s';

ALTER TABLE compute_members ADD COLUMN groups_version text;

GRANT UPDATE (groups_version) ON compute_members TO krishiv_platform_xorg;
