- Internal: an MCP client can register and ask for a person's consent (`/api/v1/auth/clients`, `/api/v1/auth/authorize`,
  `/api/v1/me/client-consent`). The console has no page for it yet.
- Upgrade: a new migration adds the tables of MCP clients and their consents; no existing row changes its meaning.
