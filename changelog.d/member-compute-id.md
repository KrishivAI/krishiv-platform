- Fixed: the query list and history show the statement text, the engine's end and the usage of a query on a compute
  `platformd` started. Members had no `krishiv.compute.id`, so their events named the host and records ingest refused
  them all. Every new member is now given `<workspace id>/<compute id>`, and ingest takes that name. The text stays
  masked as the engine sends it.
- Upgrade: members already running keep the old setting until they are replaced: restart a compute to see the
  statement text of its queries.
