- Added: the router wakes a stopped compute when a client connects (`wake = on_connect`): one call to the compute
  manager per name, the connection held until the table names a running member (100 s by default, set per
  installation up to 150 s), with per-compute wake limits per source and in all, and caps on held connections.
  A compute already starting is held without a wake call, also in a router configured with no `router_id`. Wake
  calls are counted by answer (`krishiv.router.wakes`).
