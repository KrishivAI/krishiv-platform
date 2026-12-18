-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
-- A service principal's name is unique in its organization by its fold, as a team's is: a second one of the same
-- `name_key` is refused by this index, so two creates or renames that race cannot both land (the handler answers
-- `409`). A delete removes the row, so the name is free again. People may share a name.
SET lock_timeout = '5s';

CREATE UNIQUE INDEX principals_service_name ON principals (org_id, name_key) WHERE kind = 'service';
