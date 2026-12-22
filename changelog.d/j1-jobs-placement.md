- Added: a job's run gets its compute: the shared compute the job names (with `RUN` on it, started if it is stopped),
  or a job compute of the named size, or of the smallest size for `auto`. A run whose compute may not be started
  waits and says why (`compute_refused`, or `quota` when a quota or the queue of starts holds it). A workspace holds at most 500 job computes.
