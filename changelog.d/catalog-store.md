- Added: the catalog's store tables (catalogs, schemas, objects, tables, views, functions) with names that are
  case-insensitive and case-preserving, compared in NFC by the engine's Unicode fold, and the reserved catalog,
  schema and object names refused as `KRISHIV_NAME_RESERVED`. A name holds no U+0000 and no unassigned or
  private-use code point, and the catalog does not start on a database whose name keys were made by another fold.
