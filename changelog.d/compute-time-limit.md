- Added: `limits.time_limit_seconds` of a `local` or `docker` compute is set on every leaf of its resource-group
  document as `perQueryExecutionTimeLimit` for a member on engine 0.3 or later; a statement that runs longer ends
  with `KRISHIV_QUERY_TIMEOUT`. `enforcement.time_limit_seconds` reads `locked` while every live member takes it,
  `pending` while any runs an older engine (whose document leaves the limit out).
- Fixed: a restart or resize whose old member refuses every kill no longer holds the start slot for ever: after
  its drain grace and five more minutes the new member starts.
