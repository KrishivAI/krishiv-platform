- Added: the compute routes under `/api/v1/w/{ws}/computes`: list and read by name, create (or register an
  existing server with `backend: registered`), `PATCH` as a JSON merge patch with `If-Match`, `DELETE`, and
  `:start`, `:stop` and `:restart`, each answering its operation. `platformd serve` mounts them; a compute's
  rights come from the caller's workspace role, and its creator holds all three.
- Added: when the install offers a backend other than `registered` and an available size, setup makes the compute
  `default` in the workspace `default` (size XS, or the first available size when XS is not offered; owned by the
  first person, started at once) and names it the workspace's MCP compute (stored; the MCP statements route does
  not read it yet); deleting it clears that. Otherwise setup makes no compute.
- Added: `GET /api/v1/w/{ws}/compute-sizes`, the install's sizes with `available`.
- Fixed: `openapi.json` lists the compute routes.
- Upgrade: migration `20261209140000_workspace_agent_settings` adds the table `workspace_agent_settings` (the
  workspace's MCP compute); nothing to do.
