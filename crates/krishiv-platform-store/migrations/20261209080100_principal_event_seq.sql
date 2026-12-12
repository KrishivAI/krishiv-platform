-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv authors
-- principals.event_seq: the sequence number of the principal's own outbox subject (`principal`: the
-- organization-scope `role.changed` today, `principal.state_changed` later). Every writer of an event with that
-- subject takes it by `UPDATE principals SET event_seq = event_seq + 1 ... RETURNING event_seq`, which locks the
-- principal's row, so two writers serialise and a pruned outbox never sends the sequence back (`max(outbox.seq) + 1`
-- did).
SET lock_timeout = '5s';

ALTER TABLE principals
    ADD COLUMN event_seq bigint NOT NULL DEFAULT 0 CHECK (event_seq >= 0);
