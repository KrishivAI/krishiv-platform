- Added: console, Recently deleted (`/w/{ws}/catalog/~deleted`): dropped catalogs, schemas and objects with the
  days left before their purge, a schema's tree under it, Undrop (a reused name asks for a new one, `UNDROP ... AS`)
  and Delete now (purge, after a confirm step). It filters by kind, and shows one schema's or catalog's dropped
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
- Changed: console, the console's own pages under the Catalog start with `~` (`~deleted`, `~new-table`), so no
  catalog name is reserved.
- Added: console, a volume's Files tab: uploads run one file at a time and say whether a file waits, is checked or is
  being sent. An object store host the browser's policy cannot name (one with `_`) is logged at start, and only
  uploads from the browser need another address.
- Internal: console skeletons of the Catalog explorer, object pages and Table from a file, the catalog API's
  draft shapes (browse, lookup, comment, commits, dropped list, undrop, purge; volume files and uploads) in the
  console's API stub, and the journey tests (J15, J17) as `fixme` where the page is not built yet.
