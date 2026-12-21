- Changed: in the console, the pages and parts the server does not serve yet are hidden, so no link or menu leads to an
  error. Pages refresh by asking again every 30 seconds while their tab is visible, instead of over an event stream.
  Home offers the sample data itself. A compute's Sessions, Workload and Events tabs, its advice, the comparison of two
  job runs, completion and the read estimate in the SQL editor, the estimate before a table's sample, and recent items
  and search in the command palette are not shown. "Run again" on a query opens its text in the editor where the server
  has no files. A test fails when the console calls a route that is not in the server's `openapi.json`, except for a
  short list that names the work that adds each route.
