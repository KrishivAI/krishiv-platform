- Changed: console, the Catalog page is one table of the workspace's catalogs with type, owner, number of schemas and
  creation date. "Mine" and the type filter are kept in the address. "New catalog" makes a catalog from the page,
  for people who may, and "Register a database" is in the page's "More actions" menu.
- Changed: console, Home shows "Load data" beside "New query" to people who can open the catalog, and each line under
  "Needs attention" has a button that opens it.
- Changed: console, sharing says what the people you add will get before you add them, and the list of keys includes the
  keys of the search box.
- Added: `GET /api/v1/w/{ws}/me/capabilities` says under `verbs.catalog` whether the caller may create a catalog, and
  under `verbs.connection` whether they may create a connection.
