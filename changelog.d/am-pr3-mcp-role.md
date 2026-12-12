- Added: the platform MCP role's first part: MCP over streamable HTTP at `/w/{workspace}/mcp` with OAuth
  protected-resource metadata and sessions bound to the signed-in principal, the tool vocabulary 0.1
  (`server_status`, and `run_query` through the platform's internal statement route), and the refusal of any tool
  argument that looks like a secret (`KRISHIV_MCP_SECRET_IN_ARGUMENT`).
