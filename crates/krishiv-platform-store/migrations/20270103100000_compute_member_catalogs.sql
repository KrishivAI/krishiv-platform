-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
-- A running compute takes up the catalogs made after it started.
--
-- `declared_catalogs` holds the engine names of the catalogs the member's settings declared when its object was made;
-- they are fixed for the member's life. The reconcile loop compares them with the workspace's catalogs and replaces a
-- member that lacks one and runs nothing. Null means "not known" (a member from before this column): it is never
-- replaced for its catalogs.
SET lock_timeout = '5s';

ALTER TABLE compute_members ADD COLUMN declared_catalogs text[];

GRANT UPDATE (declared_catalogs) ON compute_members TO krishiv_platform_xorg;

-- When a page of the statement's result was last read; null until the first read. The replacement waits for a result that
-- nobody has read yet. `updated_at` does not tell it: the housekeeping moves it on for an ended statement as well.
ALTER TABLE console_statements ADD COLUMN result_read_at timestamptz;

-- The loop asks that replacement with the cause `platform_replace` on the claim row, as a person's `:restart` does with
-- `restart`.
ALTER TABLE compute_claims DROP CONSTRAINT compute_claims_start_cause_check;
ALTER TABLE compute_claims ADD CONSTRAINT compute_claims_start_cause_check
    CHECK (start_cause IN ('platform_replace', 'restart', 'resize', 'scheduled', 'start', 'wake', 'statement'));
