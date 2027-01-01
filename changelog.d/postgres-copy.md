- Added: an `ingest` task of a job copies tables of a registered PostgreSQL database, with `"source": {"catalog": "crm"}`.
  `full` replaces the copy's rows at each run; `append` adds the rows above the highest value of a `cursor` column. It
  needs engine 0.4.0 and the same settings as a query in place, and waits for the same part of the data plane.
- Added: **Copy tables** on the page of a database's schema in the console. It makes a job that copies the chosen tables on
  a schedule.
- Added: the type `timestamp_ntz` for the columns of a table load.
- Changed: an ingest task that fails because of a column's type says `KRISHIV_INGEST_TYPE_NOT_LOADED`, and one whose mode or
  cursor has changed says `KRISHIV_INGEST_SETTINGS_CHANGED`.
