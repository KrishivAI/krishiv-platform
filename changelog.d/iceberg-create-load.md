- Added: the Iceberg REST routes `loadTable` (with `ETag` and `304`, `snapshots=refs`) and `createTable` (plain and
  `stage-create`) for managed Iceberg tables; a staged table's first commit through
  `updateTable`. Vended keys come later.
