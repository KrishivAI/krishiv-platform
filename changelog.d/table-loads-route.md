- Added: `POST /api/v1/w/{ws}/table-loads` loads one uploaded file of a managed volume into a table: `preview` reads
  its first 1,000 rows, `create` makes a new managed Iceberg table from it and `append` adds its rows to a table that
  is there. It answers 202 with an operation, whose `progress` names the step and, at the end, the rows and the table;
  `GET /api/v1/w/{ws}/table-loads/{operation}/preview` returns a preview's columns and rows to the person who asked.
  CSV, JSON and Parquet files are read. The caller needs `READ` on the volume, `RUN` on the compute and `CREATE TABLE`
  or `WRITE`. A create that fails leaves no table, unless somebody else wrote to it or renamed it meanwhile, or it is not
  known whether the rows arrived (`KRISHIV_LOAD_OUTCOME_UNKNOWN`). Each load is recorded in the audit log as
  `table.load`, refusals too. The routes are there on installs with a managed storage root whose
  computes run on the `local` backend.
