- Added: API, a run has `first_job_version`, the number of the job version it started with. `job_version` is the version
  of its last repair.
- Fixed: console, Repair on a run that was already repaired with a newer version named that version as the one the run
  started with. It now offers, and lists the tasks of, the version the run did start with.
- Fixed: console, a Repair tried again after a lost answer keeps its idempotency key until the repair is known to have
  started, also when the server answers that the first request is still running.
