- Added: `POST /api/v1/w/{ws}/samples:install` makes catalog `samples`, schema `tpch` and the eight TPC-H tables
  (scale 0.1, generated with tpchgen-cli; not a TPC Benchmark result) from files shipped in the image, so it needs
  no network; a second install makes no second copy. It is refused with `409` (`KRISHIV_SAMPLE_CATALOG_TAKEN`)
  while the workspace has another catalog named `samples`, fails as a `409`-class conflict
  (`KRISHIV_SAMPLE_NAME_TAKEN`) when a schema or table of the user's own holds one of the sample's names inside it,
  and installs again once every sample table was dropped.
- Internal: `deploy/samples/build.sh` builds the image's sample bundle; `DirBundle` reads it, row counts from
  each file's Parquet footer.
- Upgrade: the migration `20261206090000_sample_installs` adds a new empty table and its grants; its foreign
  key holds a short lock on `workspaces` (5 s lock timeout). Nothing to do before or after the upgrade.
