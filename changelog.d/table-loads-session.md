- Added: a table load runs in its own engine session with its own plan: it reads the one file it names, casts each
  column to its declared type, appends by name and commits once per idempotency key. Each load is a statement row
  with origin `load`.
- Upgrade: migration `20261221130000_console_statement_loads` adds `load` to the statement origins and recreates
  the MCP reads index; no action is needed.
