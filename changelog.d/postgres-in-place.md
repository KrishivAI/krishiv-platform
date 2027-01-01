- Added: queries read the tables of a registered PostgreSQL database in place, by the name `catalog.schema.table` and with
  the caller's own `READ`. They find a table in the same lists as the catalog's pages, so they work once the part of the
  data plane that reads those lists is there. Each time a compute gets the password, the audit log says so, and a
  refused read of a table that the caller sees is there too.
- Added: two settings of `platformd`, `KRISHIV_COMPUTES_LOCAL_ENGINE_FOREIGN_CATALOGS` (off by default, needs engine
  0.4.0) and `KRISHIV_COMPUTES_LOCAL_ENGINE_FOREIGN_NETWORKS` (the private networks where such databases are). An engine
  may reach the named networks with everything it connects to, not with these databases alone.
- Changed: `GET /api/v1/w/{ws}/connections/{con}/sessions` also lists the sessions of queries, with `kind` `read`.
- Upgrade: two migrations add columns to `connection_tasks`.
