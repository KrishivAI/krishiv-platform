-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv authors
-- The outbox (API1-2; `api.md` section 3): one row per event, inserted in the transaction that makes the change,
-- **without** a position. The relay, one holder at a time (`relay_lease`, now with a fencing epoch), gives
-- positions to committed rows in its own transaction as the position role, so a reader that asks "after a
-- position" never misses a row that committed late. Readers see stamped rows only.
SET lock_timeout = '5s';

-- The relay's fencing number (the note's section 2.4 rule): a take-over raises it, and the stamping transaction
-- checks it while it holds the row `FOR UPDATE`. The table-level `SELECT` grants of the first migration cover it.
ALTER TABLE relay_lease ADD COLUMN epoch bigint NOT NULL DEFAULT 0;

-- A table whose rows the relay stamps (`tenancy.md` section 5). Called after `tenancy_apply`, it makes the
-- position the relay's alone:
-- - the application role keeps `SELECT` and may `INSERT` the content columns only: never `position`,
--   `positioned_at` or `insert_order` (so not `OVERRIDING SYSTEM VALUE` either), and no `UPDATE` or `DELETE`, so a
--   row written by a request has no position and its content never changes;
-- - the cross-organization role keeps `SELECT` (subscribers read as it) and `DELETE` (housekeeping removes old
--   rows), and loses `INSERT` and `UPDATE`;
-- - the position role gets `SELECT` on the insert order and `position` (and on `org_id` when `read_org`; an
--   install-wide record table has none), `UPDATE (position, positioned_at)`, a select policy that sees every
--   organization and an update policy that admits a row only while its `position` is null, so a position is set
--   once and nothing else changes.
-- A positioned table has the columns `insert_order`, `position` and `positioned_at`; the catalog check compares
-- each with this function's output on a scratch table.
CREATE FUNCTION position_apply(tbl regclass, read_org boolean DEFAULT true)
RETURNS void
LANGUAGE plpgsql
SET search_path = pg_catalog, public, pg_temp
AS $fn$
DECLARE
    content text;
BEGIN
    SELECT string_agg(quote_ident(attname), ', ' ORDER BY attnum) INTO content
    FROM pg_attribute
    WHERE attrelid = tbl AND attnum > 0 AND NOT attisdropped
      AND attname NOT IN ('insert_order', 'position', 'positioned_at');
    EXECUTE format('REVOKE INSERT, UPDATE, DELETE ON %s FROM krishiv_platform_app', tbl);
    EXECUTE format('REVOKE INSERT, UPDATE ON %s FROM krishiv_platform_xorg', tbl);
    EXECUTE format('GRANT INSERT (%s) ON %s TO krishiv_platform_app', content, tbl);
    EXECUTE format('GRANT SELECT (%sinsert_order, position), UPDATE (position, positioned_at) ON %s '
                   'TO krishiv_platform_position', CASE WHEN read_org THEN 'org_id, ' ELSE '' END, tbl);
    EXECUTE format('CREATE POLICY position_read ON %s FOR SELECT TO krishiv_platform_position USING (true)', tbl);
    EXECUTE format('CREATE POLICY position_stamp ON %s FOR UPDATE TO krishiv_platform_position '
                   'USING (position IS NULL) WITH CHECK (position IS NOT NULL)', tbl);
END
$fn$;
REVOKE EXECUTE ON FUNCTION position_apply(regclass, boolean) FROM PUBLIC;

-- Positions: taken only by the stamping transaction, which holds the relay's lease row, so they rise in the order
-- the rows are stamped. A rolled-back stamp leaves a hole, which a reader "after a position" does not notice.
CREATE SEQUENCE outbox_position AS bigint;
GRANT USAGE ON SEQUENCE outbox_position TO krishiv_platform_position;

-- An organization table: `workspace_id` is an ordinary nullable column (`api.md` section 3), the stream filters by
-- it. `type`, `subject`, `seq`, `actor`, `data` and `schema` are TA4.10's envelope; `data` holds ids and states,
-- never content or a secret. `insert_order` orders the stamping: a later change of one subject waited for the
-- earlier one's commit (the subject's row lock), so it was inserted later and is stamped after it. `positioned_at`
-- is when the relay stamped the row: a row's age for removal counts from there, so a row stamped late (relay down,
-- a long transaction) is still readable for the stream's hour. A purged workspace takes its events with it (they
-- name nothing a reader can still open).
CREATE TABLE outbox (
    org_id uuid NOT NULL REFERENCES organizations (id),
    id uuid NOT NULL,
    workspace_id uuid,
    type text NOT NULL CHECK (type ~ '^[a-z][a-z0-9_]*(\.[a-z][a-z0-9_]*)+$' AND length(type) <= 127),
    subject_type text NOT NULL CHECK (subject_type ~ '^[a-z][a-z0-9_]{0,62}$'),
    subject_id uuid NOT NULL,
    seq bigint NOT NULL CHECK (seq > 0),
    actor jsonb NOT NULL,
    data jsonb NOT NULL,
    schema integer NOT NULL CHECK (schema > 0),
    created_at timestamptz NOT NULL DEFAULT now(),
    insert_order bigint GENERATED ALWAYS AS IDENTITY,
    position bigint,
    positioned_at timestamptz,
    PRIMARY KEY (org_id, id),
    FOREIGN KEY (org_id, workspace_id) REFERENCES workspaces (org_id, id) ON DELETE CASCADE,
    CHECK ((position IS NULL) = (positioned_at IS NULL))
);
-- `seq` rises by one per subject: a repeat is refused while the rows are kept, so two changes cannot share
-- one.
CREATE UNIQUE INDEX outbox_subject_seq ON outbox (org_id, subject_type, subject_id, seq);
-- A stream reads its scope's rows after a position: one workspace's, or the organization's own (null workspace).
-- Not partial, so it also serves the workspace foreign key's cascade (a workspace delete finds its rows by it).
CREATE INDEX outbox_scope_position ON outbox (org_id, workspace_id, position);
-- The organization's newest position (`read_after`'s bound, `start_position`): one probe, not a scan of every
-- other organization's newer rows.
CREATE INDEX outbox_org_position ON outbox (org_id, position) WHERE position IS NOT NULL;
-- The relay finds the rows still without a position.
CREATE INDEX outbox_unstamped ON outbox (insert_order) WHERE position IS NULL;
-- Housekeeping removes a prefix by position and finds the youngest rows by age.
CREATE INDEX outbox_position_all ON outbox (position) WHERE position IS NOT NULL;
CREATE INDEX outbox_positioned_at ON outbox (positioned_at, position) WHERE position IS NOT NULL;
SELECT tenancy_apply('outbox', 'organization');
SELECT position_apply('outbox');

-- How far housekeeping has removed the outbox: every row at or below `removed_through` is gone, and no later row
-- can get a position at or below it. A stream whose `Last-Event-ID` is below it answers "reload". Install-wide:
-- the removal is one prefix of the positions of every organization.
CREATE TABLE outbox_floor (
    one boolean PRIMARY KEY DEFAULT true CHECK (one),
    removed_through bigint NOT NULL DEFAULT 0,
    -- The cut a removal run is working towards in batches; equal to `removed_through` between runs.
    removing_through bigint NOT NULL DEFAULT 0,
    CHECK (removing_through >= removed_through)
);
INSERT INTO outbox_floor DEFAULT VALUES;
GRANT SELECT ON outbox_floor TO krishiv_platform_app;
GRANT SELECT, UPDATE ON outbox_floor TO krishiv_platform_xorg;
