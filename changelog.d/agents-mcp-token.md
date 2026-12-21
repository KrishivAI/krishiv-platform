- Internal: `POST /api/v1/auth/mcp-token` trades an allowed MCP client's code or refresh token for a 15-minute token of
  one workspace (RFC 6749 form and errors), audited as `mcp_token.issue`. No MCP address accepts the token yet.
