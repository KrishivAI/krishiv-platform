- Internal: catalog API and UNDROP (0.2, draft): the shapes of the catalog browse routes, "Recently deleted",
  `:undrop` and `:purge` (not mounted yet), and the journey J17 recover tests (ignored until built).
- Upgrade: the migration `20261211170000_catalog_dropped_by` adds the nullable column `deleted_by` and an index of
  dropped rows to `catalogs`, `schemas` and `objects`; nothing to do.
