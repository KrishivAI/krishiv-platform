-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
-- Certification (DC-1): a person's mark on a table, view, materialized view or streaming table that it is certified
-- or deprecated. The row is the truth; the reserved tag `krishiv.certification` only holds the right to write it.
-- New table and triggers only: nothing existing is locked past the catalog change.
SET lock_timeout = '5s';

-- One certification per object, `object_type` and `object_id` as `grants` names them. `changed_since`: when the
-- object first changed after it was certified (schema, owner or view definition); the mark stays.
CREATE TABLE certifications (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    object_type text NOT NULL CHECK (object_type IN ('table', 'view', 'materialized_view', 'streaming_table')),
    object_id text NOT NULL,
    status text NOT NULL CHECK (status IN ('certified', 'deprecated')),
    note text NOT NULL CHECK (char_length(note) BETWEEN 1 AND 2000),
    replacement_type text CHECK (
        replacement_type IN ('table', 'view', 'materialized_view', 'streaming_table')
    ),
    replacement_object_id text,
    certified_by uuid NOT NULL,
    certified_at timestamptz NOT NULL DEFAULT now(),
    changed_since timestamptz,
    PRIMARY KEY (org_id, workspace_id, object_type, object_id),
    CHECK ((replacement_type IS NULL) = (replacement_object_id IS NULL)),
    FOREIGN KEY (org_id, workspace_id) REFERENCES workspaces (org_id, id)
);
CREATE INDEX certifications_list ON certifications (org_id, workspace_id, certified_at, object_id);
SELECT tenancy_apply('certifications', 'workspace');

-- A new owner or a changed view definition marks the certification, whoever writes it. A table's schema change is
-- marked by the catalog's commit, which is the only place that sees it.
CREATE FUNCTION certification_changed_by_owner()
RETURNS trigger
LANGUAGE plpgsql
SET search_path = pg_catalog, public, pg_temp
AS $fn$
BEGIN
    UPDATE certifications SET changed_since = now()
    WHERE org_id = NEW.org_id AND workspace_id = NEW.workspace_id AND object_id = NEW.id::text
          AND changed_since IS NULL;
    RETURN NULL;
END
$fn$;
REVOKE EXECUTE ON FUNCTION certification_changed_by_owner() FROM PUBLIC;
CREATE TRIGGER certification_owner AFTER UPDATE OF owner_id ON objects
    FOR EACH ROW WHEN (OLD.owner_id IS DISTINCT FROM NEW.owner_id)
    EXECUTE FUNCTION certification_changed_by_owner();

CREATE FUNCTION certification_changed_by_view()
RETURNS trigger
LANGUAGE plpgsql
SET search_path = pg_catalog, public, pg_temp
AS $fn$
BEGIN
    UPDATE certifications SET changed_since = now()
    WHERE org_id = NEW.org_id AND workspace_id = NEW.workspace_id AND object_id = NEW.object_id::text
          AND changed_since IS NULL;
    RETURN NULL;
END
$fn$;
REVOKE EXECUTE ON FUNCTION certification_changed_by_view() FROM PUBLIC;
CREATE TRIGGER certification_view AFTER UPDATE OF dialects, schema_json ON views
    FOR EACH ROW WHEN (OLD.dialects IS DISTINCT FROM NEW.dialects OR OLD.schema_json IS DISTINCT FROM NEW.schema_json)
    EXECUTE FUNCTION certification_changed_by_view();
