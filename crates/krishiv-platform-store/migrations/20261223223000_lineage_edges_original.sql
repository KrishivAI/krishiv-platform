-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
-- LI-1c: whether any run that is not a copy recorded an edge. The graph leaves out the others unless it is asked
-- for copies. Edges stored before this count as original.
SET lock_timeout = '5s';

ALTER TABLE lineage_edges ADD COLUMN has_original boolean NOT NULL DEFAULT true;
ALTER TABLE lineage_edges ALTER COLUMN has_original SET DEFAULT false;
