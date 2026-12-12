- Added: the catalog's trash and `UNDROP` for objects, schemas and catalogs. A soft drop keeps the object in the
  trash for its period (7 days in the open edition; views, functions, metric views and registered models always
  7 days), fixed at the drop. A `CASCADE` drop stamps one drop time on the whole tree, so `UNDROP` of the parent
  restores exactly the children dropped with it; `UNDROP ... AS <name>` restores under a new name. Models, MCP
  services, spaces, secrets, external tables and foreign catalogs are deleted at once.
- Added: the housekeeping work `catalog.trash_purge` deletes due views, functions and metric views, one hour
  after their time in the trash ends (a margin for clock differences between nodes). Due objects
  with files (managed tables, volumes) stay held in the trash, never visible or undroppable, until a folder purger
  is registered; with one, the purge stops past 50 objects or 5 TB in one run.
- Upgrade: the migration `20261208173700_catalog_trash` adds the purge indexes on catalogs and schemas and gives
  the cross-organization role `UPDATE (updated_at)` on `objects` (the purge's row lock); nothing to do.
