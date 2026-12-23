-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
--
-- RT2-f (C-6): how a member's catalog calls name the person they act for (`platform-c6-act-as-statement.md`,
-- "Which path a member uses"). Fixed when the member starts, from the engine release it starts with, never from
-- anything the member sends:
--
-- - `member_token`: the member's `kind=compute` token and `x-krishiv-act-as-user` (today's check); customer code
--   is refused on it.
-- - `statement`: only a `kind=statement` token exchanged for the statement's signed assertion; a `kind=compute`
--   token no longer opens the catalog, with or without the header.
--
-- Existing rows get `member_token`: a member an older `platformd` started has the old settings, even when its
-- engine is new enough. The column goes once the lowest supported engine has the feature.
SET lock_timeout = '5s';

ALTER TABLE compute_members
    ADD COLUMN act_as_path text NOT NULL DEFAULT 'member_token' CHECK (act_as_path IN ('member_token', 'statement'));

-- The reconcile loop writes the path with the member's start (`claims::update_member`).
GRANT UPDATE (act_as_path) ON compute_members TO krishiv_platform_xorg;
