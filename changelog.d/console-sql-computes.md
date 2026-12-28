- Added: in the console's SQL editor, a Chart tab that draws a result, a dialog that shares the text of a query, a
  Schedule link that starts a new job from the open file, and links that open a file at a line and column.
- Added: a compute's page lists the queries that ran on it.
- Changed: the Computes, Queries and Query pages have one head, one row of facts and links as tabs; the Query page puts
  the SQL first, with where it ran and what it is connected to beside it.
- Fixed: opening a tab that is a link keeps the keyboard focus on that tab and the page where it was scrolled to.
- Fixed: the query list and a query's page take a compute's id from the computes list (`cmp_`) as well as the stored
  id of the records, so filtering queries by compute finds them.
