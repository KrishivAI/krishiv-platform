- Fixed: a running compute takes up a catalog made after it started, without a person's restart. The platform replaces
  the compute's member once nothing runs on it and no start waits; statements sent meanwhile wait for the new one. A
  dropped catalog replaces nothing.
- Internal: a compute's event `CatalogsChanged` says that its member is replaced for a new catalog, and a start of that
  kind has the cause `platform_replace`.
- Upgrade: the migration adds `compute_members.declared_catalogs`, `console_statements.result_read_at` and the start
  cause `platform_replace`. Restart a compute that was started before the upgrade finished once; until then it does not
  take up new catalogs by itself.
