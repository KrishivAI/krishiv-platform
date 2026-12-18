- Added: console, Recently deleted (`/w/{ws}/catalog/__deleted`): dropped catalogs, schemas and objects with the
  days left before their purge, a schema's tree under it, Undrop (a reused name asks for a new one, `UNDROP ... AS`)
  and Delete now (purge, after a confirm step that names how many items and how much data go). Delete now says why it
  is refused: only a workspace admin may, or too much would go at once. It filters by kind, and shows one schema's or catalog's dropped
  tree on its own (its "objects with it" link, or "Recently deleted here" on a catalog or schema page); the
  filters stay in the address. Draft: the routes follow the catalog API's draft shapes and are not served yet.
- Added: console, a table or view page (`/w/{ws}/catalog/{catalog}/{schema}/{name}`): its comment, edited on
  the version shown ("Changed since you opened it" when someone changed it first), and the Columns (masked columns
  say so), Details and History tabs; History shows a commit's restore statement to copy and run. Draft: the routes
  follow the catalog API's draft shapes and are not served yet.
- Added: console, the Catalog explorer (`/w/{ws}/catalog`) lists the catalogs you can use and opens any object by
  its dotted name ("Go to"); a catalog page lists its schemas and a schema page its objects, each a link to its own
  page. Draft: the routes follow the catalog API's draft shapes and are not served yet.
- Added: console, a table or view page's Sample tab: `SELECT * FROM <name> LIMIT 100` on your current compute,
  run only when you ask. It first shows what the plan reads on a running compute, or that a stopped compute starts
  first; the rows show in a grid with the run's cost. Draft: the routes are not served yet.
- Added: console, a volume's Files tab: its files by folder, and uploads of up to 100 files, each sent part by
  part straight to storage and then completed, one file at a time; each says whether it waits, is checked or is being
  sent, and a failed one is cancelled and offers "Upload again". An object store host the browser's policy cannot
  name (one with `_`) is logged at start, and only uploads from the browser need another address. A CSV, TSV,
  JSON or Parquet file has a "Make a table" link. Draft: the routes are not served yet.
- Added: console, Table from a file (`/w/{ws}/catalog/__new-table`, "+ New"): pick a volume's file or upload one,
  check the first 1,000 rows as your compute reads them (`read_files`) with a proposed type per column, each one
  correctable, and choose what happens to values a type cannot hold (they become empty, the column stays text, or
  stop); then create a table, add the rows to one (columns matched by name) or replace one, with the statement
  shown before it runs. It ends on the table's page. Draft: the routes are not served yet.
- Added: console, grants beside the object: a table, view or volume page has a Grants tab, and a catalog or schema page
  lists its grants. They show who holds which right and where it comes from; a person with MANAGE can grant and
  revoke there. Draft: the routes are not served yet.
- Added: console, an external Postgres database (`/w/{ws}/catalog/__connect`, "+ New"): pick or create a connection
  (it names a secret, never a password), test it and give the database a catalog name. A connection's page shows what
  the test found, its limits and open sessions; the database's schemas, tables and columns are listed live in the
  Catalog and in the SQL editor's tree. Draft: the routes are not served yet.
- Changed: console, the console's own pages under the Catalog start with `__` (`__deleted`, `__new-table`), a
  prefix the catalog already reserves at every level, so no name a person can create is taken.
- Internal: console skeletons of the Catalog explorer, object pages, the catalog API's
  draft shapes (browse, lookup, comment, commits, dropped list, undrop, purge; volume files and uploads) in the
  console's API stub, and the journey tests (J15, J17) as `fixme` where the page is not built yet.
