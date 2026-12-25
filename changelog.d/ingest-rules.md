- Internal: the rules of batch ingest (`krishiv-platform-ingest`): the definition of an `ingest` task with its checks, and
  which load of a stream comes next after a retry, a rollback, changed settings or expired snapshots. No job can have an
  `ingest` task yet.
