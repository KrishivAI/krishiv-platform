-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
-- A team's name is unique in its organization by its fold (`Team.name`; ID1-5): a
-- second team of the same `name_key` is refused by this index, so two creates or renames that race cannot both
-- land (the handler answers `409`). People and service principals may share a name; only teams are unique.
SET lock_timeout = '5s';

CREATE UNIQUE INDEX principals_team_name ON principals (org_id, name_key) WHERE kind = 'team';
-- local renumber: see #51/#52 clash
