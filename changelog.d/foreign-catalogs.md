- Added: a PostgreSQL database can be registered as a catalog, `POST /api/v1/w/{ws}/catalogs` with `kind` `foreign`, a
  connection and a database. Its schemas, tables and columns are read from the database and cut to the caller's grants.
  Without a data plane that takes the role `external` the lists answer `KRISHIV_FOREIGN_NO_WORKER`. Queries do not read
  these tables yet.
- Added: `PATCH /api/v1/w/{ws}/catalogs/{cat}` changes a registered database's schemas and stricter read limits, and
  `POST /api/v1/w/{ws}/catalogs/{cat}:refresh` reads its lists again.
- Added: `GET /api/v1/w/{ws}/connections/{con}/sessions` lists what is signed in to the database now.
- Added: the console registers a database, shows its schemas, tables and columns, and shows a connection's sessions.
- Upgrade: two migrations add columns to `catalogs` and `connection_tasks`.
