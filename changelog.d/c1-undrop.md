- Internal: catalog API and UNDROP (0.2, draft): the shapes of the catalog browse routes, "Recently deleted",
  `:undrop` and `:purge` (not mounted yet), and the journey J17 recover tests (ignored until built).
- Upgrade: the migrations `20261212110000_catalog_dropped_by` to `20261212110400` add the nullable columns `deleted_by`
  to `catalogs`, `schemas` and `objects` and `purge_requested_at` to `objects`, with an index of dropped rows on each
  table, built while the previous version reads and writes; nothing to do.
- A grant can no longer be added on a catalog, schema or object that is in the trash (`404`); one can still be revoked
  there, and stays revoked after an `UNDROP`.
