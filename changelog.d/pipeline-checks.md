- Added: data checks for pipelines. A file under `checks/` gives a dataset conditions with the action `warn`; after a
  run the rows that fail them are counted and shown in the run's `checks` in the API. A check that could not be counted
  is `not_measured`, with a reason, and never passed. `drop`, `fail` and `quarantine` are refused at deploy.
