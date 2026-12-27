- Added: `GET /api/v1/w/{ws}/sandboxes` lists the caller's sandboxes (every sandbox for who manages the workspace),
  `GET …/sandboxes/{sandbox}` shows one, and `POST …/sandboxes/{sandbox}:stop` stops it and answers with an operation.
  The lists stay empty for now: no server starts a sandbox yet.
- Added: the workspace setting `sandbox.min_isolation` raises the weakest isolation that a sandbox of the workspace may have.
- Added: metrics for the active sandboxes, the time a start takes, the stops by reason, and the sandboxes found without a row.
- Internal: the identity directory of a sandbox, and a stop of the sandboxes of a removed owner.
- Upgrade: a migration adds a column to the empty table of the sandboxes.
- Internal: the Docker backend of an install of one person checks that sandboxes reach this machine's listeners. When a
  firewall closes them it makes no sandbox, and says which port is closed and what to allow
  (`KRISHIV_SANDBOX_HOST_UNREACHABLE`).
- Added: the audit event `sandbox.backend.capability_changed`, an event of the install. It is written when a sandbox backend is first
  seen and when what it can do changes, such as a firewall that no longer keeps sandboxes off this machine, and it
  names the cause.
- Internal: the ports of this machine that the Docker backend of an install with several people keeps sandboxes off are
  taken from the configuration. `KRISHIV_SANDBOXES_WALL_EXTRA_PORTS` adds those of other programs.
- Internal: the sandbox backends offer their checks of the machine as library calls, for a later `krishiv doctor`. Each
  has a name, a state (ok, warning or failure), a reason and the fix. Nothing calls them yet.
