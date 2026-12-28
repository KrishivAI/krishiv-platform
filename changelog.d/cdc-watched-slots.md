- Added: a replication slot that someone else made on a Postgres source can be recorded to be watched
  (`POST /api/v1/w/{ws}/connections/{con}/slots`), listed (`GET /api/v1/w/{ws}/cdc/slots`) and removed from the watch
  (`DELETE /api/v1/w/{ws}/connections/{con}/slots/{slot}`). The platform never drops such a slot.
