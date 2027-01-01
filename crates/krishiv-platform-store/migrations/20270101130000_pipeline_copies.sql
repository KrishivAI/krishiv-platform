-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
-- Copies of pipelines: a person's own, or one for a pull request.
--
-- A copy is a pipeline of its own that writes to its own schemas. `copy_of` names the pipeline it was made from, and
-- `copied_at` when it was made last: a copy that comes back from the trash starts again. `base_version` is the version
-- of the source it was made from. A copy ends at `expires_at`.
--
-- Who a person's copy belongs to is its owner. There is no unique index for "one copy for each owner": an owner who is
-- handed the pipelines of another may then have two, and that hand-over must not fail. The call that makes a copy looks
-- for one under the workspace's lock.

SET lock_timeout = '5s';

ALTER TABLE pipelines
    ADD COLUMN copy_of uuid,
    ADD COLUMN copy_kind text CHECK (copy_kind IN ('per_user', 'per_pr')),
    ADD COLUMN pr_ref integer CHECK (pr_ref > 0),
    -- What tells it apart in the names of its schemas. It stays when its owner's name changes.
    ADD COLUMN copy_label text CHECK (copy_label ~ '^[a-z0-9_]{1,40}$'),
    ADD COLUMN base_version uuid,
    -- What was chosen: the datasets, as the caller gave them.
    ADD COLUMN selection jsonb CHECK (jsonb_typeof(selection) = 'object'),
    -- How much of the production inputs it reads, absent for all of it.
    ADD COLUMN sampled jsonb CHECK (jsonb_typeof(sampled) = 'object'),
    ADD COLUMN copied_at timestamptz,
    ADD COLUMN last_update_at timestamptz,
    ADD COLUMN expires_at timestamptz,
    ADD CONSTRAINT pipelines_copy_is_whole CHECK (
        CASE WHEN copy_of IS NULL
            THEN num_nonnulls(copy_kind, pr_ref, copy_label, base_version, selection, sampled, copied_at, last_update_at, expires_at) = 0
            ELSE num_nulls(copy_kind, copy_label, base_version, selection, copied_at, last_update_at, expires_at) = 0
                AND copy_of <> id
                AND (copy_kind = 'per_pr') = (pr_ref IS NOT NULL)
        END
    ),
    ADD CONSTRAINT pipelines_copy_of_fkey FOREIGN KEY (org_id, workspace_id, copy_of)
        REFERENCES pipelines (org_id, workspace_id, id) DEFERRABLE INITIALLY DEFERRED,
    ADD CONSTRAINT pipelines_base_version_fkey FOREIGN KEY (org_id, workspace_id, base_version)
        REFERENCES pipeline_versions (org_id, workspace_id, id) DEFERRABLE INITIALLY DEFERRED;
CREATE INDEX pipelines_copies ON pipelines (org_id, workspace_id, copy_of, owner_principal) WHERE copy_of IS NOT NULL;
CREATE INDEX pipelines_copies_end ON pipelines (expires_at) WHERE copy_of IS NOT NULL AND deleted_at IS NULL;

-- The copy that a schema belongs to. Only this says that a schema is a copy's, never its name.
ALTER TABLE schemas ADD COLUMN copy_of uuid;
-- The dataset's table in the live version. `table_id` is the newest deploy's, which binds its tables before it is live.
ALTER TABLE pipeline_datasets ADD COLUMN live_table_id uuid;
-- A deploy binds its tables after step 3. So not where one is open from there on, or was replaced there by a deploy that
-- is not live: nothing says which tables it has bound. The next version that is live fills it.
-- The owner of the tables is held to the policies too (FORCE) and names no workspace here.
ALTER TABLE pipeline_datasets NO FORCE ROW LEVEL SECURITY;
ALTER TABLE pipeline_versions NO FORCE ROW LEVEL SECURITY;
UPDATE pipeline_datasets d SET live_table_id = d.table_id
    WHERE d.retired_at IS NULL AND NOT EXISTS (SELECT 1 FROM pipeline_versions v WHERE v.org_id = d.org_id
        AND v.workspace_id = d.workspace_id AND v.pipeline_id = d.pipeline_id
        AND (v.state = 'pending' AND v.deploy_step >= 3 OR v.state = 'superseded' AND v.deploy_step IN (3, 4)
            AND NOT EXISTS (SELECT 1 FROM pipeline_versions l WHERE l.org_id = v.org_id
                AND l.workspace_id = v.workspace_id AND l.pipeline_id = v.pipeline_id AND l.state = 'live'
                AND l.number > v.number)));
ALTER TABLE pipeline_versions FORCE ROW LEVEL SECURITY;
ALTER TABLE pipeline_datasets FORCE ROW LEVEL SECURITY;
CREATE INDEX schemas_copies ON schemas (org_id, workspace_id, copy_of) WHERE copy_of IS NOT NULL;
