- Added: The API follows each PostgreSQL table that a pipeline reads the changes of: its state, lag, last error and
  history. One table can be detached and one can be synced again. No run reads changes yet.
- Added: A deploy that makes or drops a replication slot on a source asks for a confirmation, and so do pausing and
  deleting a pipeline that has one. A slot that could not be dropped is listed as orphaned until it is dropped or marked
  as handled. Slots are not yet dropped on the source: that needs the worker that signs in to it.
- Added: `POST /api/v1/w/{ws}/connections/{con}:cdc-check` checks whether a PostgreSQL source is ready for a change stream.
  It answers `503` until an install has the worker that signs in to the source.
- Added: PostgreSQL connections take a `replication_user`, which cannot be the user that queries run as.
- Added: A pipeline can be deployed with datasets that read through a PostgreSQL or Kafka connection. The person who
  deploys it and its owner both need `USE` on the connection.
- Changed: The host, port and database of a connection cannot change while a pipeline has a replication slot there.
- Changed: A pipeline run that the engine has not started yet waits while the pipeline is deployed, and then runs the
  new version.
- Changed: A workspace whose pipelines have replication slots on a source database is not deleted until the slots are
  dropped.
- Upgrade: A migration adds the tables `ingest_streams`, `ingest_events` and `resync_requests`, and columns to
  `cdc_slots`. Slots that are already watched stay as they are. Nothing has to be done.
