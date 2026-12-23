- Added: `GET /api/v1/w/{ws}/computes/{compute}/events` lists what happened to a compute (members made, ready,
  drained, failed), newest first, in pages. It needs `USE` on the compute; a compute the caller may not see answers
  `404`. The console's compute page shows its Events part.
- Added: `GET /api/v1/w/{ws}/computes/{compute}/capabilities` says which engine views (sessions, workload, advisor) the
  compute's running engine has, and the engine version that adds each.
- Added: `GET /api/v1/w/{ws}/computes/{compute}/sessions` lists the sessions open on a running compute, and
  `POST …/sessions/{session}:close` ends one. With `RUN` a caller sees and closes their own; with `MANAGE` everybody's.
- Added: `GET /api/v1/w/{ws}/computes/{compute}/workload` lists the resource groups of a running compute's engine. The
  counters in it (running, queued, memory, scanned bytes) need `MANAGE`.
- Added: `GET /api/v1/w/{ws}/trust-roots.pem` answers the roots a client of the workspace's computes trusts. The
  console's compute page shows its Sessions, Workload and trust-root parts.
