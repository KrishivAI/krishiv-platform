-- no-transaction
-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
-- The alerts that fire, which the alerts' evaluator counts at every pass (20261230160000).
--
-- Built CONCURRENTLY so writes to `alert_states` go on during the build; that cannot run in a transaction, so this
-- file is `-- no-transaction` (sqlx's marker, which must be its first line) and holds this one statement. A build that
-- fails leaves an INVALID index of this name, and the rerun then refuses with "already exists" rather than accept it:
-- `DROP INDEX CONCURRENTLY alert_states_firing` and migrate again.
CREATE INDEX CONCURRENTLY alert_states_firing ON alert_states (alert_id) WHERE firing;
