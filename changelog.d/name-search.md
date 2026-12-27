- Added: search by part of a name: `GET /api/v1/w/{ws}/search?q=` answers the catalogs, schemas, tables and other
  objects whose name holds the text, the exact name first. `sales.ord` looks for `ord` in the schemas that match
  `sales`. The answer has only what the caller may see, and does not tell that there is more they may not.
- Added: the console's search box (Ctrl+K) and "Go to" on the Catalog page find a catalog, schema, table or other object
  by part of its name, also one no page has opened yet.
