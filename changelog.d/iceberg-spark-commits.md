- Fixed: the Iceberg REST catalog accepts a commit whose files are named `file:/path`, as Spark writes them for a
  table on local storage. They were refused as lying outside the table's folder.
- Fixed: Spark can read the metadata tables of an Iceberg REST table (`ns.table.snapshots`, `ns.table.files`). Loading,
  checking, dropping, renaming or committing to something under a nested namespace answers `404`, not `400`.
