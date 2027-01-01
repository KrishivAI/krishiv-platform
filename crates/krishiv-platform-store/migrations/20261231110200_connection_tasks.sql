-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
--
-- The tasks the data plane does against a customer's database for a connection:
-- today its test. A task names the secret and its version, never a value. The
-- value is given out once, to the instance that claimed the task:
-- `released_at` is when that was decided and recorded, before the value was
-- opened, and `opened_at` when it was open and answered.
--
-- A row goes seven days after it was made, as its operation does.

SET lock_timeout = '5s';

CREATE TABLE connection_tasks (
    org_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    -- The id of the task's operation.
    id uuid NOT NULL,
    -- No foreign key: a connection may be deleted while its task is open.
    connection_id uuid NOT NULL,
    kind text NOT NULL CHECK (kind IN ('test')),
    -- The options the task runs with; the connection's own may differ.
    options jsonb NOT NULL CHECK (jsonb_typeof(options) = 'object'),
    -- The kind's secret slot, and the secret and version that fill it.
    slot text NOT NULL CHECK (slot <> ''),
    secret_id uuid NOT NULL,
    secret_version bigint NOT NULL CHECK (secret_version > 0),
    rotates boolean NOT NULL DEFAULT false,
    connection_version bigint NOT NULL CHECK (connection_version > 0),
    state text NOT NULL DEFAULT 'queued' CHECK (state IN ('queued', 'claimed', 'done', 'expired')),
    -- The data plane instance that has the task.
    claimed_by text,
    claimed_at timestamptz,
    -- While queued: until when it waits. Once claimed: until when it may run.
    deadline timestamptz NOT NULL,
    released_at timestamptz,
    opened_at timestamptz,
    ended_at timestamptz,
    created_by uuid NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (org_id, workspace_id, id),
    FOREIGN KEY (org_id, workspace_id) REFERENCES workspaces (org_id, id),
    CHECK ((claimed_by IS NULL) = (claimed_at IS NULL)),
    CHECK (state <> 'claimed' OR claimed_at IS NOT NULL),
    CHECK (state <> 'queued' OR claimed_at IS NULL),
    CHECK (released_at IS NULL OR claimed_at IS NOT NULL),
    CHECK (opened_at IS NULL OR released_at IS NOT NULL),
    CHECK ((ended_at IS NOT NULL) = (state IN ('done', 'expired')))
);
CREATE INDEX connection_tasks_open ON connection_tasks (deadline) WHERE state IN ('queued', 'claimed');
-- An instance of the data plane names a task by its id alone.
CREATE INDEX connection_tasks_id ON connection_tasks (id);
CREATE INDEX connection_tasks_connection ON connection_tasks (org_id, workspace_id, connection_id);
CREATE INDEX connection_tasks_age ON connection_tasks (created_at);

SELECT tenancy_apply('connection_tasks', 'workspace');

-- A password goes to the data plane only while the install has one organization. The transaction that hands one out
-- holds this lock shared from that question to its commit, and one that makes another organization live takes it
-- alone, so neither commits between the other's question and commit.
CREATE FUNCTION organizations_come_alone()
RETURNS trigger
LANGUAGE plpgsql
SET search_path = pg_catalog, public, pg_temp
AS $fn$
BEGIN
    PERFORM pg_advisory_xact_lock(hashtextextended('organizations_live', 0));
    RETURN NEW;
END
$fn$;
REVOKE EXECUTE ON FUNCTION organizations_come_alone() FROM PUBLIC;
CREATE TRIGGER organizations_come_alone BEFORE INSERT ON organizations
    FOR EACH ROW EXECUTE FUNCTION organizations_come_alone();
CREATE TRIGGER organizations_come_back_alone BEFORE UPDATE ON organizations
    FOR EACH ROW WHEN (OLD.deleted_at IS NOT NULL AND NEW.deleted_at IS NULL)
    EXECUTE FUNCTION organizations_come_alone();
