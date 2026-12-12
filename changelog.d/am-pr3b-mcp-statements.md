- Added: `POST /internal/v1/mcp/statements` on the program-internal listener, which the platform MCP's `run_query`
  calls as its `platform-mcp` role, naming the principal, client and token id it verified. The route answers only
  for a live MCP token, refuses a statement that holds a secret, needs `RUN` on the compute and returns the rows as
  text within the caps (1,000 rows and 200,000 bytes at most). The 30-second cap is passed to the statement runner,
  which must stop the run at it (the `StatementComputes::run` contract); a stopped run's text says
  `Stopped after N seconds (max_seconds)`. The route attempts one `mcp_statement.run` audit write for each
  statement, however it ends, and withholds the rows of a successful statement when that write fails.
- Changed: the store-free part of the API frame (route entries, the error shape, extractors, internal callers,
  OpenAPI pieces) is its own crate, `krishiv-platform-http`, which the MCP role depends on instead of the
  store-backed `krishiv-platform-api`; `krishiv-platform-api` re-exports it unchanged.
