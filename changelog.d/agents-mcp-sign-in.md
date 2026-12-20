- Internal: an MCP client can register and ask for a person's consent (`/api/v1/auth/clients`, `/api/v1/auth/authorize`,
  `/api/v1/me/client-consent`). No route gives such a client a token yet, and the console has no page for it.
- Upgrade: a new migration adds the tables of MCP clients and their consents; no existing row changes its meaning.
