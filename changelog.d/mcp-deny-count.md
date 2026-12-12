- Changed: an agent that repeats the same refused MCP statement no longer floods the audit log. Past 10 identical
  refusals a minute, the rest are counted into one `mcp_statement.run` summary record of that minute instead of a
  row each (past 100 refusals of one principal a minute, one `access.deny` summary). A refusal that names no
  reason is recorded as `permission_denied`.
