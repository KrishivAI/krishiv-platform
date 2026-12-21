- Added: workspace context for agents. Workspace admins write business terms, table relationships and verified queries with
  `/api/v1/w/{ws}/context`; members read the published ones whose tables they may all see. The platform MCP answers them
  with three read tools: `get_table_context`, `list_verified_queries` and `search_terms`.
