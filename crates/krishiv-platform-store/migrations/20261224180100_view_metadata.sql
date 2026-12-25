-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
-- The Iceberg metadata document of a view (CT-T12 part 1). A view made before it, or by another route, has none: the
-- Iceberg REST routes list it and answer 404 for its load.
SET lock_timeout = '5s';
ALTER TABLE views ADD COLUMN metadata jsonb;
