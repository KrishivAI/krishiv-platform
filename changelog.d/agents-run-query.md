- Added: the platform MCP's `run_query` runs. The statement runs as the signed-in person, in a session that only
  reads, on the compute the address names or on the workspace's default MCP compute; whoever may run statements on
  that compute in the console may run them here. The answer holds at most 1,000 rows and 200,000 bytes, read for at
  most 30 seconds, and says which of these cut it. A cut, a time-out or a client that hangs up stops the statement.
- Added: `KRISHIV_MCP_COMPUTE_STARTING`. A stopped compute is started by the call; when it isn't ready in the
  call's time, nothing ran and the answer says to try again.
- Changed: a missing `RUN` is recorded on the one `mcp_statement.run` audit record, with the grants that were
  checked. A service principal cannot run `run_query` yet.
- Changed: a person's agent reads over Flight SQL, on the member's Spark Connect port, unless the member takes its
  statements under a signed act-as token. A new member turns Flight SQL on and accepts `platformd`'s
  `platform-mcp` certificate for it.
