- Added: the store computes a workspace member's onboarding steps on read from the install's own records, so no
  call can mark a step done; a step is done only once its record exists.
- Changed: a refused call's denial counter is raised with one statement per key, which keeps a flood of denials
  cheaper.
- Upgrade: the migration `20261130150000_onboarding_steps` builds a partial index on `audit_records` and holds a
  SHARE lock on its partitions while it runs, so audit writes wait for it. An install with large audit volumes
  first runs `CREATE INDEX CONCURRENTLY` on each existing partition with the migration's exact columns and
  predicate (any name, no parent index); the migration then attaches those indexes instead of building them. The
  migration's header has the statement.
