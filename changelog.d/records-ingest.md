- Added: the query-history collector (`krishiv-platform-collector`): it reads a compute member's event files, keeps
  a buffer across restarts and hands batches on in order; on one machine it runs as a task of `platformd`.
- Added: the records ingest (`krishiv-platform-records`): a batch is checked (one member, in order, duplicates
  dropped, days outside the kept window counted) and written in one transaction to `query_live`, `query_history`
  and `ingest_positions`. `POST /internal/compute/v1/records:ingest` serves it on the compute-internal listener
  (a collector token only; its member comes from the token); `records::entries()` gives `platformd` the module's
  routes. `platformd` does not mount the compute-internal listener or start the collector task yet.
- Added: each state change of a live query (`queued`, `running`, `finished`, `failed`, `denied`, `cancelled`) is
  sent as a `query.state` event in the same transaction, numbered 1, 2, 3 per query; the event carries ids and the
  state only, never the statement. The interval close and the sweep do not send it yet.
- Security: the cross-organization role never reads a query's statement or principal; it ends or replaces a
  history row only through two definer functions bound to the holder's organization and workspace, and it may
  insert an outbox event's content columns only (never its position).
- Added: a console or MCP statement's query keeps its source (`sql_editor`, `agent`) when the engine's own end is
  ingested, before or after the platform's; a client's tag named `source` does not replace it.
