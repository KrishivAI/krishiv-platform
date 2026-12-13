- Added: `POST /api/v1/w/{ws}/{catalogs|schemas|objects}/{id}:undrop` brings a dropped catalog, schema or object back
  with its grants, under another name with `as_name`; `:purge` deletes one for good before its period ends. Each writes
  an audit record and an event.
- Added: `GET /api/v1/w/{ws}/dropped`, "Recently deleted": the dropped catalogs, schemas and objects the caller owns or
  dropped (all of them for a workspace admin), newest first, with who dropped each, what an undrop brings back, what a
  purge deletes and whether the name is taken. It filters by `kind`, `within`, `parent` and `name`.
- Added: creating, changing or dropping a namespace and dropping or renaming a table over Iceberg REST each write an
  audit record (`schema.create`, `schema.update`, `schema.drop`, `object.drop`, `object.rename`) and an event; a call
  refused for a missing privilege writes a `denied` record.
- Internal: catalog API (0.2, draft): the shapes of the catalog browse routes (not mounted yet).
- Upgrade: the migrations `20261212110000_catalog_dropped_by` to `20261212110400` add the nullable columns `deleted_by`
  to `catalogs`, `schemas` and `objects` and `purge_requested_at` to `objects`, with an index of dropped rows on each
  table, built while the previous version reads and writes; `20261212110500_catalog_trash_parent_locks` lets the purge
  lock the rows of `schemas` and `catalogs`; `20261212110600` and `20261212110700` add an index by object to `grants`
  and `grant_versions`, built the same way. Nothing to do.
- Fixed: drops, undrops, grants and the purge of the trash take their locks in one order, so none of them deadlocks
  with another; an undrop can no longer restore an object under a schema, or a schema under a catalog, that is being
  dropped at the same time.
- Changed: a grant can no longer be added on a catalog, schema or object that is in the trash (`404`); one can still
  be revoked there by its owner, a workspace admin or the one who dropped it and still manages it, and stays revoked
  after an `UNDROP`. A grant on a secret that is being dropped waits for the drop
  and is then refused, so none is left behind.
- Added: `platformd` runs the purge of the trash (`catalog.trash_purge`), and the grants on a purged or hard-deleted
  catalog, schema or object, and on the paths of a volume, are deleted with it. It logs `trash_purge_held` when the
  dropped objects it has to keep past their time change. Dropping an external table over
  Iceberg REST now deletes its grants too.
