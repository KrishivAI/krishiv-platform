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

-- The tables the dataset wrote before the one in table_id. They hold rows of its sources and can be taken out of the
-- trash, so a block holds on them too.
ALTER TABLE pipeline_datasets ADD COLUMN former_table_ids uuid[] NOT NULL DEFAULT '{}';

-- Whether dataset_sources has the indirect sources of the pipeline too. False for one that was deployed before they were
-- recorded, until its next deploy or run writes them: a policy that reaches one of its sources is refused until then,
-- because what else holds those rows is not known.
ALTER TABLE pipelines ADD COLUMN sources_complete boolean NOT NULL DEFAULT false;

-- What is known of the tables that the datasets wrote before this: those of retired sources, those that lineage saw a
-- run write, and those with the dataset's name, in the trash too. The owner of the tables is held to the policies too
-- (FORCE) and names no workspace here, so the tables are read and written without them for this one statement.
ALTER TABLE pipeline_datasets NO FORCE ROW LEVEL SECURITY;
ALTER TABLE dataset_sources NO FORCE ROW LEVEL SECURITY;
ALTER TABLE lineage_edges NO FORCE ROW LEVEL SECURITY;
ALTER TABLE objects NO FORCE ROW LEVEL SECURITY;
ALTER TABLE schemas NO FORCE ROW LEVEL SECURITY;
ALTER TABLE catalogs NO FORCE ROW LEVEL SECURITY;
UPDATE pipeline_datasets d SET former_table_ids = f.ids
FROM (
    SELECT p.org_id, p.workspace_id, p.id, array_agg(DISTINCT t.id ORDER BY t.id) AS ids
    FROM pipeline_datasets p
    CROSS JOIN LATERAL (
        SELECT s.target_table_id AS id FROM dataset_sources s
        WHERE s.org_id = p.org_id AND s.workspace_id = p.workspace_id AND s.dataset_id = p.id
        UNION
        SELECT e.target_id FROM lineage_edges e
        WHERE e.org_id = p.org_id AND e.workspace_id = p.workspace_id AND e.kind = 'pipeline'
          AND e.target_kind = 'table' AND e.target_name = p.name
        UNION
        SELECT o.id FROM objects o
        JOIN schemas c ON c.org_id = o.org_id AND c.workspace_id = o.workspace_id AND c.id = o.schema_id
        JOIN catalogs g ON g.org_id = c.org_id AND g.workspace_id = c.workspace_id AND g.id = c.catalog_id
        WHERE o.org_id = p.org_id AND o.workspace_id = p.workspace_id AND o.kind = 'table'
          AND lower(g.name || '.' || c.name || '.' || o.name) = lower(p.name)
    ) t
    WHERE t.id IS NOT NULL AND t.id IS DISTINCT FROM p.table_id
      AND p.kind <> 'temporary_view'
    GROUP BY p.org_id, p.workspace_id, p.id
) f
WHERE d.org_id = f.org_id AND d.workspace_id = f.workspace_id AND d.id = f.id;
ALTER TABLE pipeline_datasets FORCE ROW LEVEL SECURITY;
ALTER TABLE dataset_sources FORCE ROW LEVEL SECURITY;
ALTER TABLE lineage_edges FORCE ROW LEVEL SECURITY;
ALTER TABLE objects FORCE ROW LEVEL SECURITY;
ALTER TABLE schemas FORCE ROW LEVEL SECURITY;
ALTER TABLE catalogs FORCE ROW LEVEL SECURITY;

-- Read with every load of a table, so only the few blocked datasets are in it.
CREATE INDEX pipeline_datasets_blocked ON pipeline_datasets (org_id, workspace_id)
    WHERE policy_block <> '[]'::jsonb;
