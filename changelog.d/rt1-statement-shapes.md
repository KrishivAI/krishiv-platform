- Added: the compute answer says whether a page may send statements to the compute itself: `statements` with
  `available` and a `reason` (`no_member`, `engine_has_no_statements`, `engine_lacks_compute_audience`,
  `job_compute`, `registered`), and `endpoints.statements`. No engine offers it yet, so every compute answers
  unavailable and the console keeps `platformd`'s statement routes.
- Internal: shapes of the statement token (its own audience per compute, the answer of a mint, who may mint, the
  body, the limits and the audit action) and of a workspace's list of allowed origins with its rules. Nothing
  serves them yet.
