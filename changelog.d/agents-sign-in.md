- Added: an agent signs in to a workspace's MCP address with one of its credentials (`POST /api/v1/auth/mcp-token`,
  `grant_type=client_credentials`) and works as itself: its own role, its own default compute, its own audit records.
  Its token lasts at most 15 minutes and ends with the credential, or when the agent is suspended or deleted.
- Internal: OIDC sign-in is tested against a real Keycloak, which CI starts beside Postgres and MinIO.
