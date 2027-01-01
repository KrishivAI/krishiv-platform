- Added: `POST /api/v1/w/{ws}/dashboards/{dashboard}:run` takes a `version`: when another version of the dashboard is stored,
  nothing starts and the answer is `412`. Home uses it for its charts.
- Added: a dashboard run takes `only_running`: a compute that does not run is left alone, and the answer says so
  instead of starting it.
- Added: the recent runs of a job say when each run ended (`ended_at`), and a job has its run that ended last (`last_ended_run`),
  however many newer ones were skipped or still run.
