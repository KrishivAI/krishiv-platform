-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
-- Policy blocks on the datasets of pipelines (design platform-0.3-mv-streaming-tables.md sections 5 and 7.2).
--
-- pipeline_datasets.policy_block is a list of {id, source, policy, since, released_at, released_by, reason}: one entry for
-- each policy that reached a source after the dataset was deployed. An entry without released_at blocks every read of
-- the dataset's tables by a principal who does not read all of that source.
SET lock_timeout = '5s';

-- A source that the dataset's own text does not name, but that it reads through a temporary view or another dataset of
-- its pipeline, is indirect. Policies count on it; lineage and the staleness of the dataset do not.
ALTER TABLE dataset_sources ADD COLUMN indirect boolean NOT NULL DEFAULT false;

-- The tables the dataset wrote before the one in table_id, recorded from now on. They hold rows of its sources and can
-- be taken out of the trash, so a block holds on them too.
ALTER TABLE pipeline_datasets ADD COLUMN former_table_ids uuid[] NOT NULL DEFAULT '{}';

-- Whether dataset_sources has every source, the indirect ones too, that the pipeline ever read. False for a pipeline
-- that was made before they were recorded, and it stays false once it was deployed: what its tables hold rows of is not
-- known, and nor are the tables it wrote before. A policy that reaches one of its sources is refused until the
-- pipeline is deleted and its tables are gone. A new pipeline is written with true.
ALTER TABLE pipelines ADD COLUMN sources_complete boolean NOT NULL DEFAULT false;

-- Read with every load of a table, so only the few blocked datasets are in it.
CREATE INDEX pipeline_datasets_blocked ON pipeline_datasets (org_id, workspace_id)
    WHERE policy_block <> '[]'::jsonb;
