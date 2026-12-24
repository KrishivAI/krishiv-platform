- Changed: a running query's usage samples are kept, one per worker, and an hour that is still open is split between
  its running queries by the CPU time they used so far, not by wall time.
