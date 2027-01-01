- Changed: lists of schemas, tables and other objects read each page from an index, so a schema with many thousands of
  tables lists quickly. The Platform API now lists catalogs, schemas and objects by the bytes of their names, as the
  Iceberg REST catalog does.
- Upgrade: two migrations build indexes on `objects` and `schemas` without blocking writes; on a catalog with many
  tables they take a while.
- Upgrade: a page token of the Platform API's lists of catalogs, schemas and objects from before the upgrade is refused
  with `400`, because the order of the names changed; start the list again without it.
