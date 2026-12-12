- Internal: the test harness names its template with the database's UTC date as well as the migration set, so a
  template migrated yesterday (holding yesterday's `records_history` partition window) is not copied today.
