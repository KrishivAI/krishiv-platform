-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
-- OP2-3: the freshness and volume rules of tables: the loads they read, the rest of the state row, and their events.
SET lock_timeout = '5s';

-- The state of a table's rules, on the row that already holds its mute. `base_count`: the rows in the table at the end
-- of the last closed load, null when that is not known. `v2_deletes`: the table can have position deletes that were
-- written before format version 3, so its count cannot be worked out from a snapshot's summary; true until a commit shows a
-- table without any, because nothing is known of the time before this migration. The two times are when
-- the pass has to look at the table again; both are null while no rule can fire (warm-up, muted, in the trash, or
-- already looked at).
ALTER TABLE table_quality_state
    ADD COLUMN base_count bigint CHECK (base_count >= 0),
    ADD COLUMN v2_deletes boolean NOT NULL DEFAULT true,
    ADD COLUMN late_after_at timestamptz,
    ADD COLUMN load_closes_at timestamptz;
CREATE INDEX table_quality_state_late ON table_quality_state (late_after_at) WHERE late_after_at IS NOT NULL;
CREATE INDEX table_quality_state_closes ON table_quality_state (load_closes_at) WHERE load_closes_at IS NOT NULL;

-- The last 20 closed loads of a table and its open one. A load is a run of data commits. `end_count`: the rows after its
-- last commit; null when not known. `appended`: the rows its appends added; null when it had none, and a part of them
-- when `appends_known` is false. `added_rows`: one of its commits was not a delete only.
CREATE TABLE table_loads (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    table_id uuid NOT NULL,
    first_at timestamptz NOT NULL,
    last_at timestamptz NOT NULL,
    closed boolean NOT NULL DEFAULT false,
    commits integer NOT NULL CHECK (commits > 0),
    end_count bigint CHECK (end_count >= 0),
    appended bigint CHECK (appended >= 0),
    appends_known boolean NOT NULL DEFAULT true,
    added_rows boolean NOT NULL DEFAULT false,
    operations text[] NOT NULL DEFAULT '{}',
    PRIMARY KEY (org_id, workspace_id, table_id, first_at),
    FOREIGN KEY (org_id, workspace_id) REFERENCES workspaces (org_id, id),
    CHECK (last_at >= first_at)
);
SELECT tenancy_apply('table_loads', 'workspace', 'org_id', ARRAY['org_id', 'workspace_id', 'table_id']);
CREATE UNIQUE INDEX table_loads_open ON table_loads (org_id, workspace_id, table_id) WHERE NOT closed;

-- The three kinds. `rule_id` and `subject_id` are the table's id.
ALTER TABLE alert_events
    DROP CONSTRAINT alert_events_kind_check,
    ADD CONSTRAINT alert_events_kind_check
        CHECK (kind IN ('query_long', 'query_failures', 'queue_wait', 'compute_stopped', 'access_refused', 'run_failed',
                        'run_long', 'chart', 'table_late', 'table_volume_drop', 'table_small_load')),
    DROP CONSTRAINT alert_events_subject_kind_check,
    ADD CONSTRAINT alert_events_subject_kind_check
        CHECK (subject_kind IN ('query', 'compute', 'compute_event', 'principal', 'workspace', 'run', 'alert',
                                'alert_run_as', 'table')),
    ADD CONSTRAINT alert_events_table_check
        CHECK ((subject_kind = 'table') = (kind IN ('table_late', 'table_volume_drop', 'table_small_load'))
               AND (subject_kind <> 'table' OR subject_id = rule_id));
DROP INDEX alert_events_open;
CREATE UNIQUE INDEX alert_events_open ON alert_events (org_id, workspace_id, kind, rule_id, subject_kind, subject_id)
    WHERE resolved_at IS NULL AND kind IN ('query_failures', 'queue_wait', 'access_refused', 'chart', 'table_late',
                                           'table_volume_drop', 'table_small_load');
-- The pass's search for table events that closed 30 days ago, over all workspaces.
CREATE INDEX alert_events_table_resolved ON alert_events (resolved_at)
    WHERE resolved_at IS NOT NULL AND subject_kind = 'table';
-- That search, and the `WHERE` of the trigger below.
GRANT SELECT (subject_kind, rule_id, resolved_at) ON alert_events TO krishiv_platform_xorg;

-- What a table leaves behind when it goes: into the trash, its open events close and the pass has nothing to look at;
-- deleted, its events, state and loads go with it, in the same transaction. A trigger, because a table is trashed and
-- deleted by many statements (a drop, a schema's, the sample catalog's, the trash's purge, an external table's) and
-- one that forgot would leave an alert about a table that is not there. It runs as the caller, under the caller's
-- tenancy. The state row first, as the pass and the commit path lock it: an event the pass is about to open is
-- committed and seen here, or not opened.
CREATE FUNCTION objects_table_quality()
RETURNS trigger
LANGUAGE plpgsql
SET search_path = pg_catalog, public, pg_temp
AS $fn$
BEGIN
    IF TG_OP = 'DELETE' THEN
        DELETE FROM table_quality_state s
        WHERE s.org_id = OLD.org_id AND s.workspace_id = OLD.workspace_id AND s.table_id = OLD.id;
        DELETE FROM table_loads l
        WHERE l.org_id = OLD.org_id AND l.workspace_id = OLD.workspace_id AND l.table_id = OLD.id;
        DELETE FROM alert_events e
        WHERE e.org_id = OLD.org_id AND e.workspace_id = OLD.workspace_id AND e.rule_id = OLD.id::text
          AND e.subject_kind = 'table';
        RETURN NULL;
    END IF;
    UPDATE table_quality_state s SET late_after_at = NULL, load_closes_at = NULL
    WHERE s.org_id = OLD.org_id AND s.workspace_id = OLD.workspace_id AND s.table_id = OLD.id;
    UPDATE alert_events e SET resolved_at = greatest(e.fired_at, statement_timestamp())
    WHERE e.org_id = OLD.org_id AND e.workspace_id = OLD.workspace_id AND e.rule_id = OLD.id::text
      AND e.subject_kind = 'table' AND e.resolved_at IS NULL;
    RETURN NULL;
END
$fn$;
REVOKE EXECUTE ON FUNCTION objects_table_quality() FROM PUBLIC;
CREATE TRIGGER objects_table_quality_trashed AFTER UPDATE OF deleted_at ON objects
    FOR EACH ROW WHEN (NEW.kind = 'table' AND OLD.deleted_at IS NULL AND NEW.deleted_at IS NOT NULL)
    EXECUTE FUNCTION objects_table_quality();
CREATE TRIGGER objects_table_quality_deleted AFTER DELETE ON objects
    FOR EACH ROW WHEN (OLD.kind = 'table')
    EXECUTE FUNCTION objects_table_quality();
