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
CREATE INDEX schemas_copies ON schemas (org_id, workspace_id, copy_of) WHERE copy_of IS NOT NULL;
