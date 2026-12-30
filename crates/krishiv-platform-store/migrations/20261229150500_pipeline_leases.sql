-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
--
-- Who carries on a continuous pipeline. One process at a time holds the lease of a pipeline; a claim raises its
-- epoch, and every write about the pipeline's run checks both, so that a process that was replaced writes nothing.

SET lock_timeout = '5s';

ALTER TABLE pipelines
    -- Set by a restore: runs that the restored database does not know of may still write. Nothing starts until an
    -- administrator says that the old computes are stopped.
    ADD COLUMN writer_unproven boolean NOT NULL DEFAULT false,
    -- The run whose writing a person asked to take over.
    ADD COLUMN takeover_update_id uuid;

CREATE TABLE pipeline_leases (
    org_id           uuid NOT NULL,
    workspace_id     uuid NOT NULL,
    pipeline_id      uuid NOT NULL,
    lease_owner      uuid,
    lease_epoch      bigint NOT NULL DEFAULT 0,
    lease_expires_at timestamptz,
    -- How far the events of the engine's run were read.
    events_position  bigint,
    -- When the pipeline was started again after a failure, in the last hour.
    restarts         timestamptz[] NOT NULL DEFAULT '{}',
    -- Why it is not started again until a person starts it.
    failed_class     text,
    failed_at        timestamptz,
    -- A failure before this no longer counts: a person started the pipeline then.
    failures_from    timestamptz,
    PRIMARY KEY (org_id, workspace_id, pipeline_id),
    FOREIGN KEY (org_id, workspace_id, pipeline_id)
        REFERENCES pipelines (org_id, workspace_id, id) ON DELETE CASCADE,
    CHECK ((lease_owner IS NULL) = (lease_expires_at IS NULL)),
    CHECK ((failed_class IS NULL) = (failed_at IS NULL))
);
SELECT tenancy_apply('pipeline_leases', 'workspace');
