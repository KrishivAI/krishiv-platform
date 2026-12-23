- Internal: a compute can ask `platformd` whether a principal may open a session on it
  (`POST /internal/compute/v1/access:check` on the compute-internal listener). It answers for the calling compute only, for
  a platform token, for `platformd`'s own statements certificate and for the platform MCP's sessions, whose token it
  reads as live or not. A refused `RUN` is an audit record, at most 10 a minute for the same caller, compute and reason
  and 100 a minute for one caller; the rest are counted. No engine asks yet.
