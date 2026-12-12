- Added: `krishiv-router`, the router for one machine: it reads the server name of a client's TLS hello without
  ending TLS, looks it up in the address table it follows from `platformd` (`GET /internal/v1/router-table` over
  the program-internal socket, kept in a snapshot file so it serves running computes while `platformd` is away),
  and copies the connection to the compute's member, with a PROXY v2 header to members that ask for one. A stale
  table wakes nothing and, after 15 minutes, refuses workspaces that asked for an allowlist. `/livez` and
  `/readyz` report the table's freshness. Waking a stopped compute and the allowlist come next.
