- Added: `GET /api/v1/w/{ws}/connectors` lists the kinds of connection, and
  `GET /api/v1/w/{ws}/connectors/{kind}/manifest` answers what a kind takes: its options with their limits and
  defaults, its secrets, and what it can do.
- Added: a PostgreSQL connection can hold a second secret, `replication_password`, for change data capture.
- Changed: a connection names its secrets by slot, `"secret_refs": {"password": "catalog.schema.secret"}`, in place of
  `secret_ref`.
