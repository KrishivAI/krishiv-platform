-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
--
-- LI-1e: which views' lineage is known, and which views have to be read again. A commit of a view only marks it here;
-- a background loop asks the engine what the view reads and writes `lineage_view_edges`. Until then, and whenever the
-- answer may be wrong, the view is `incomplete`, and a reader that decides something from the edges must refuse. A
-- live view without a row counts as incomplete too.
--
-- The triggers below do the marking, so that no writer of a view, an object, a schema or a catalog can forget it. They
-- run with the rights of the writer: the app role sees its own organisation. The cross-org role only removes trash,
-- staged rows and whole workspaces, which changes no live name, so for it they do nothing.
SET lock_timeout = '5s';

CREATE TABLE lineage_views (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    view_id uuid NOT NULL,
    incomplete boolean NOT NULL DEFAULT true,
    -- Why the view is incomplete; null when it is complete.
    reason text DEFAULT 'changed' CHECK (reason IN (
        -- Not analysed since the view, or a name that it reads, changed.
        'changed', 'name',
        -- The analysis cannot cover the view: another dialect only, a function of the catalog, a read that the engine
        -- cannot name, a name that the catalog does not have, a source view that is incomplete itself.
        'dialect', 'function', 'partial', 'unresolved', 'source_view',
        -- The engine refused or failed, or gave an answer that is not understood.
        'failed')),
    -- Counts the marks. An analysis that began at another generation is thrown away.
    generation bigint NOT NULL DEFAULT 1,
    -- The claims since the last mark, the one that made the view complete too. A mark sets it back to 0.
    attempts integer NOT NULL DEFAULT 0 CHECK (attempts >= 0),
    -- When the loop looks at the view next; null when there is nothing to do. A claim moves it into the future, so that
    -- a view whose copy died is taken up again.
    next_attempt_at timestamptz DEFAULT now(),
    -- The version of the view that the stored edges belong to, and when they were stored.
    view_version bigint,
    analysed_at timestamptz,
    PRIMARY KEY (org_id, workspace_id, view_id),
    FOREIGN KEY (org_id, workspace_id, view_id)
        REFERENCES views (org_id, workspace_id, object_id) ON DELETE CASCADE,
    CHECK (incomplete = (reason IS NOT NULL)),
    CHECK (incomplete OR (analysed_at IS NOT NULL AND view_version IS NOT NULL))
);
CREATE INDEX lineage_views_due ON lineage_views (next_attempt_at) WHERE next_attempt_at IS NOT NULL;
-- Every view that exists now is due. The owner of the tables is held to the policies too (FORCE) and names no
-- workspace here, so `views` is read without them for this one statement.
ALTER TABLE views NO FORCE ROW LEVEL SECURITY;
INSERT INTO lineage_views (org_id, workspace_id, view_id) SELECT org_id, workspace_id, object_id FROM views;
ALTER TABLE views FORCE ROW LEVEL SECURITY;
SELECT tenancy_apply('lineage_views', 'workspace', 'org_id',
                     ARRAY['org_id', 'workspace_id', 'view_id', 'next_attempt_at']);

-- The loop works for every organisation, so it registers its source of lineage with the cross-org role.
GRANT INSERT ON lineage_writers TO krishiv_platform_xorg;

-- Nothing has written view edges before this version, so the key has no rows to check.
ALTER TABLE lineage_view_edges
    ADD CONSTRAINT lineage_view_edges_view FOREIGN KEY (org_id, workspace_id, view_id)
        REFERENCES lineage_views (org_id, workspace_id, view_id) ON DELETE CASCADE;
CREATE INDEX lineage_view_edges_source_id ON lineage_view_edges (org_id, workspace_id, source_id);
COMMENT ON COLUMN lineage_view_edges.source_catalog IS
    'The key (folded form, as catalogs.name_key) of the name that the view resolved to; so are the next two.';

-- Marks the views incomplete, and every view that reads one of them, at any depth, and makes them due now. The rows
-- of one round are locked in one order, so that two writers do not wait for each other. The readers are looked up
-- again under the locks, until there are no more: an analysis that was storing its edges has them committed by then,
-- and one that comes later finds the rows locked. A further round happens only when an analysis stored edges in
-- between. It may lock out of that order; if two writers then wait for each other, Postgres ends one of them with a
-- deadlock error. That may be the change of a view or a name, which then changes nothing and can be sent again.
CREATE FUNCTION lineage_mark_views(p_org uuid, p_workspace uuid, p_views uuid[], p_reason text) RETURNS void
LANGUAGE plpgsql SET search_path = pg_catalog, public, pg_temp AS $$
DECLARE
    marked uuid[];
    locked uuid[] := ARRAY[]::uuid[];
BEGIN
    IF coalesce(cardinality(p_views), 0) = 0 THEN
        RETURN;
    END IF;
    LOOP
        WITH RECURSIVE readers AS (
            SELECT unnest(p_views) AS id
            UNION
            SELECT e.view_id
            FROM readers r
            JOIN lineage_view_edges e
              ON e.org_id = p_org AND e.workspace_id = p_workspace AND e.source_id = r.id AND e.source_kind = 'table'
        )
        SELECT array_agg(id) INTO marked FROM readers;
        EXIT WHEN marked <@ locked;
        PERFORM 1 FROM lineage_views v
        WHERE v.org_id = p_org AND v.workspace_id = p_workspace AND v.view_id = ANY (marked)
        ORDER BY v.view_id
        FOR UPDATE;
        locked := locked || marked;
    END LOOP;
    UPDATE lineage_views v
    SET incomplete = true, reason = p_reason, generation = v.generation + 1, attempts = 0, next_attempt_at = now()
    WHERE v.org_id = p_org AND v.workspace_id = p_workspace AND v.view_id = ANY (locked);
END
$$;

-- Marks every edge that was resolved through a name, and its views. A null schema or object stands for all of them.
CREATE FUNCTION lineage_mark_name(p_org uuid, p_workspace uuid, p_catalog text, p_schema text, p_object text)
RETURNS void
LANGUAGE plpgsql SET search_path = pg_catalog, public, pg_temp AS $$
DECLARE
    readers uuid[];
BEGIN
    SELECT array_agg(DISTINCT e.view_id) INTO readers
    FROM lineage_view_edges e
    WHERE e.org_id = p_org AND e.workspace_id = p_workspace AND e.source_catalog = p_catalog
      AND (p_schema IS NULL OR e.source_schema = p_schema)
      AND (p_object IS NULL OR e.source_object = p_object);
    IF readers IS NULL THEN
        RETURN;
    END IF;
    PERFORM lineage_mark_views(p_org, p_workspace, readers, 'name');
    UPDATE lineage_view_edges e
    SET incomplete = true
    WHERE e.org_id = p_org AND e.workspace_id = p_workspace AND e.source_catalog = p_catalog
      AND (p_schema IS NULL OR e.source_schema = p_schema)
      AND (p_object IS NULL OR e.source_object = p_object);
END
$$;

-- A view was made or its definition changed.
CREATE FUNCTION lineage_view_changed() RETURNS trigger
LANGUAGE plpgsql SET search_path = pg_catalog, public, pg_temp AS $$
BEGIN
    IF current_user = 'krishiv_platform_xorg' THEN
        RETURN NULL;
    END IF;
    INSERT INTO lineage_views (org_id, workspace_id, view_id)
    VALUES (NEW.org_id, NEW.workspace_id, NEW.object_id)
    ON CONFLICT DO NOTHING;
    PERFORM lineage_mark_views(NEW.org_id, NEW.workspace_id, ARRAY[NEW.object_id], 'changed');
    RETURN NULL;
END
$$;
CREATE TRIGGER lineage_view_made AFTER INSERT ON views
    FOR EACH ROW EXECUTE FUNCTION lineage_view_changed();
CREATE TRIGGER lineage_view_changed AFTER UPDATE ON views
    FOR EACH ROW
    WHEN ((OLD.dialects, OLD.security, OLD.version) IS DISTINCT FROM (NEW.dialects, NEW.security, NEW.version))
    EXECUTE FUNCTION lineage_view_changed();

-- A name of an object appeared, moved or went. A name counts from the moment that the object is live and not in the
-- trash. The object itself is marked too, for the owner decides what a view may read and the schema decides what its
-- short names mean; marking an object that is not a view does nothing.
CREATE FUNCTION lineage_object_renamed() RETURNS trigger
LANGUAGE plpgsql SET search_path = pg_catalog, public, pg_temp AS $$
DECLARE
    named record;
BEGIN
    IF current_user = 'krishiv_platform_xorg' THEN
        RETURN NULL;
    END IF;
    IF TG_OP <> 'INSERT' AND OLD.state = 'live' AND OLD.deleted_at IS NULL THEN
        SELECT c.name_key AS catalog, s.name_key AS schema INTO named
        FROM schemas s
        JOIN catalogs c ON c.org_id = s.org_id AND c.workspace_id = s.workspace_id AND c.id = s.catalog_id
        WHERE s.org_id = OLD.org_id AND s.workspace_id = OLD.workspace_id AND s.id = OLD.schema_id;
        PERFORM lineage_mark_name(OLD.org_id, OLD.workspace_id, named.catalog, named.schema, OLD.name_key);
    END IF;
    IF TG_OP <> 'DELETE' AND NEW.state = 'live' AND NEW.deleted_at IS NULL THEN
        SELECT c.name_key AS catalog, s.name_key AS schema INTO named
        FROM schemas s
        JOIN catalogs c ON c.org_id = s.org_id AND c.workspace_id = s.workspace_id AND c.id = s.catalog_id
        WHERE s.org_id = NEW.org_id AND s.workspace_id = NEW.workspace_id AND s.id = NEW.schema_id;
        PERFORM lineage_mark_name(NEW.org_id, NEW.workspace_id, named.catalog, named.schema, NEW.name_key);
    END IF;
    IF TG_OP = 'UPDATE' AND NEW.kind = 'view' THEN
        PERFORM lineage_mark_views(NEW.org_id, NEW.workspace_id, ARRAY[NEW.id], 'changed');
    END IF;
    RETURN NULL;
END
$$;
CREATE TRIGGER lineage_object_made AFTER INSERT OR DELETE ON objects
    FOR EACH ROW EXECUTE FUNCTION lineage_object_renamed();
-- Not on every update: a commit and an edit of the comment write the row as well.
CREATE TRIGGER lineage_object_renamed AFTER UPDATE ON objects
    FOR EACH ROW
    WHEN ((OLD.name_key, OLD.schema_id, OLD.state, OLD.deleted_at, OLD.owner_id)
          IS DISTINCT FROM (NEW.name_key, NEW.schema_id, NEW.state, NEW.deleted_at, NEW.owner_id))
    EXECUTE FUNCTION lineage_object_renamed();

-- The same for a schema: every name under it.
CREATE FUNCTION lineage_schema_renamed() RETURNS trigger
LANGUAGE plpgsql SET search_path = pg_catalog, public, pg_temp AS $$
DECLARE
    catalog text;
BEGIN
    IF current_user = 'krishiv_platform_xorg' THEN
        RETURN NULL;
    END IF;
    IF TG_OP <> 'INSERT' AND OLD.deleted_at IS NULL THEN
        SELECT c.name_key INTO catalog FROM catalogs c
        WHERE c.org_id = OLD.org_id AND c.workspace_id = OLD.workspace_id AND c.id = OLD.catalog_id;
        PERFORM lineage_mark_name(OLD.org_id, OLD.workspace_id, catalog, OLD.name_key, NULL);
    END IF;
    IF TG_OP <> 'DELETE' AND NEW.deleted_at IS NULL THEN
        SELECT c.name_key INTO catalog FROM catalogs c
        WHERE c.org_id = NEW.org_id AND c.workspace_id = NEW.workspace_id AND c.id = NEW.catalog_id;
        PERFORM lineage_mark_name(NEW.org_id, NEW.workspace_id, catalog, NEW.name_key, NULL);
    END IF;
    RETURN NULL;
END
$$;
CREATE TRIGGER lineage_schema_made AFTER INSERT OR DELETE ON schemas
    FOR EACH ROW EXECUTE FUNCTION lineage_schema_renamed();
CREATE TRIGGER lineage_schema_renamed AFTER UPDATE ON schemas
    FOR EACH ROW
    WHEN ((OLD.name_key, OLD.catalog_id, OLD.deleted_at) IS DISTINCT FROM (NEW.name_key, NEW.catalog_id, NEW.deleted_at))
    EXECUTE FUNCTION lineage_schema_renamed();

-- A catalog's name can also change what a two-part name means (`a.b` is schema `a`, unless a catalog `a` exists), also
-- for an analysis that is under way and has no edges yet. Catalogs change rarely, so every view is read again.
CREATE FUNCTION lineage_catalog_renamed() RETURNS trigger
LANGUAGE plpgsql SET search_path = pg_catalog, public, pg_temp AS $$
DECLARE
    org uuid := CASE WHEN TG_OP = 'DELETE' THEN OLD.org_id ELSE NEW.org_id END;
    workspace uuid := CASE WHEN TG_OP = 'DELETE' THEN OLD.workspace_id ELSE NEW.workspace_id END;
BEGIN
    IF current_user = 'krishiv_platform_xorg' THEN
        RETURN NULL;
    END IF;
    IF TG_OP <> 'INSERT' THEN
        PERFORM lineage_mark_name(org, workspace, OLD.name_key, NULL, NULL);
    END IF;
    PERFORM lineage_mark_views(org, workspace, ARRAY(
        SELECT v.view_id FROM lineage_views v WHERE v.org_id = org AND v.workspace_id = workspace), 'name');
    RETURN NULL;
END
$$;
CREATE TRIGGER lineage_catalog_made AFTER INSERT OR DELETE ON catalogs
    FOR EACH ROW EXECUTE FUNCTION lineage_catalog_renamed();
CREATE TRIGGER lineage_catalog_renamed AFTER UPDATE ON catalogs
    FOR EACH ROW
    WHEN ((OLD.name_key, OLD.deleted_at) IS DISTINCT FROM (NEW.name_key, NEW.deleted_at))
    EXECUTE FUNCTION lineage_catalog_renamed();

REVOKE EXECUTE ON FUNCTION lineage_view_changed(), lineage_object_renamed(), lineage_schema_renamed(),
    lineage_catalog_renamed(), lineage_mark_views(uuid, uuid, uuid[], text),
    lineage_mark_name(uuid, uuid, text, text, text) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION lineage_mark_views(uuid, uuid, uuid[], text),
    lineage_mark_name(uuid, uuid, text, text, text) TO krishiv_platform_app;

-- The engine is asked through the statement service, as an origin of its own. Such a statement only reads, and one that
-- finds no running compute is not run.
ALTER TABLE console_statements
    DROP CONSTRAINT console_statements_origin_check,
    ADD CONSTRAINT console_statements_origin_check CHECK (origin IN ('console', 'mcp', 'load', 'lineage')),
    DROP CONSTRAINT console_statements_mcp_reads,
    ADD CONSTRAINT console_statements_mcp_reads CHECK (NOT writes OR origin NOT IN ('mcp', 'lineage')),
    -- Unnamed where it was made: only an answer that waits for the engine can end without a start.
    DROP CONSTRAINT console_statements_check4,
    ADD CONSTRAINT console_statements_not_started CHECK (state <> 'not_started' OR origin IN ('mcp', 'lineage'));
