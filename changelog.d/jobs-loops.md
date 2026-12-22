- Added: `platformd` runs jobs: schedules fire, and SQL tasks run on a compute as the job's run-as principal, with
  retries, timeouts and cancel. It needs the computes to be configured; without them a run stays `queued`.
- Added: console: Jobs is in the workspace menu, "+ New" and the command palette.
