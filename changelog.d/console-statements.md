- Internal: the console's temporary statements: a metadata row per statement (`console_statements`, workspace row
  security), the housekeeping work that reattaches pending rows and ends stale ones, and the compute start gate a
  statement passes before it runs.
- Upgrade: the migration `20261201150000_console_statements` adds a new empty table and its grants; its foreign
  key holds a short lock on `computes` (5 s lock timeout), and it needs no step before or after the upgrade.
