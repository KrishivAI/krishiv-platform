-- no-transaction
-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
-- The teams of a principal: `active_teams_of` asks this for every access decision, and the people picker once for each
-- person it looks at. The primary key starts with the team, so without this index each call reads every team
-- membership of the organization.
--
-- Built CONCURRENTLY so writes to `team_members` go on during the build; that cannot run in a transaction, so this file
-- is `-- no-transaction` (sqlx's marker, which must be its first line) and holds this one statement. A build that fails
-- leaves an INVALID index of this name, and the rerun then refuses with "already exists" rather than accept it:
-- `DROP INDEX CONCURRENTLY team_members_principal` and migrate again.
CREATE INDEX CONCURRENTLY team_members_principal
    ON team_members (org_id, principal_id);
