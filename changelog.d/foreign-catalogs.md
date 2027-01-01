- Added: a PostgreSQL database can be registered as a catalog, `POST /api/v1/w/{ws}/catalogs` with `kind` `foreign`, a
  connection and a database. Its schemas, tables and columns are read from the database and cut to the caller's grants.
  Without a data plane that takes the role `external` the lists answer `KRISHIV_FOREIGN_NO_WORKER`. Queries do not read
  these tables yet.
- Added: `PATCH /api/v1/w/{ws}/catalogs/{cat}` changes a registered database's schemas and stricter read limits, and
  `POST /api/v1/w/{ws}/catalogs/{cat}:refresh` reads its lists again.
- Added: `GET /api/v1/w/{ws}/connections/{con}/sessions` lists what is signed in to the database now.
- Added: the console registers a database, shows its schemas, tables and columns, and shows a connection's sessions.
- Added: connections of the kind `iceberg_rest`, for a catalog outside the platform that speaks the Iceberg REST
  protocol, with a bearer token or OAuth 2 client credentials. Registered as a catalog, its namespaces and tables are
  listed by name, and a table's columns are read when somebody who may read it opens it. Queries do not read these
  tables.
- Upgrade: two migrations add columns to `catalogs` and `connection_tasks`.
- Upgrade: two more migrations change the checks of `connection_tasks`, which now also holds reads of one table.
