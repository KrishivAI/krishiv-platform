- Changed: a catalog `PATCH` of an object, and an undrop or purge of a catalog, schema or object, that was allowed and
  then failed (a stale `If-Match`, a name taken, a parent in the trash, a purge above the safety stop, a lock that
  waited too long) is taken back and leaves one `failed` audit record.
- Added: the Iceberg REST catalog's audit actions are registered in `GET /api/v1/audit/actions` (`object.create`,
  `object.drop`, `object.register`, `object.rename`, `schema.create`, `schema.drop`, `schema.update`,
  `table.commit`, `table.read`), and their records name the client, the address and the user agent of the call.
