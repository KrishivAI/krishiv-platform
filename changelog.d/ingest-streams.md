- Upgrade: two migrations add the `ingest_streams` table and the file version of a load; nothing has to be done for them.
- Added: a job can have an `ingest` task, which loads CSV, JSON and Parquet files of a volume into tables and replaces
  their rows on each run. It runs on installs whose computes read the volumes' files (the `local` backend). Loads from a
  connection, `append` and `merge` are not run yet.
