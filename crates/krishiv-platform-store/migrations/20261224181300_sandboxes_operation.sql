-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
-- The operation of a person's `:stop` of a sandbox. The request writes it in the transaction that asks the end; a
-- second `:stop` answers with the same operation. It is never cleared, and is replaced only when that operation has
-- since been removed.
-- The manager reads it and, once the sandbox is destroyed, ends the operation in that workspace's own transaction,
-- under the application role, so the cross-organization role gets no write on `operations` and none on this column.
-- No key to `operations`: a finished operation is removed after 7 days, a sandbox's row after 30.
SET lock_timeout = '5s';

ALTER TABLE sandboxes ADD COLUMN operation_id uuid;
