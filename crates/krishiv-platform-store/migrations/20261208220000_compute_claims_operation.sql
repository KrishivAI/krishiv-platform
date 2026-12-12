-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv authors
-- CM-T11 slice 1b ("Answers of the actions"): the operation of a person's `:start`, `:stop` or `:restart` still
-- in flight. The request writes it in the transaction that asks the change (claim row first, the lock order of
-- section 6.1); a second `:start` of a compute still starting answers with it (the same operation id). The
-- reconcile pass ends it once the compute is where it was asked to be (or its start failed) and clears it in
-- that workspace's own transaction, under the application role, so the cross-organization role gets no write on
-- `operations` and none on this column. No key to `operations`: a finished operation is removed after 7 days,
-- and the column is cleared when it ends.
SET lock_timeout = '5s';

ALTER TABLE compute_claims ADD COLUMN operation_id uuid;
