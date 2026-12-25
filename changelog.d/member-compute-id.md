- Fixed: the query list and history show the statement text, the engine's end and the usage of a query on a compute
  `platformd` started. Members had no `krishiv.compute.id`, so their events named the host and records ingest refused
  them all. Every new member is now given `<workspace id>/<compute id>`, and ingest takes that name. The
  engine's events also name its own session, so ingest now finds the platform's statement or job task by the query id
  and keeps one row per query, under the platform's session and user. The text stays masked as the engine sends it.
- Upgrade: members already running keep the old setting until they are replaced: restart a compute to see the
  statement text of its queries.
