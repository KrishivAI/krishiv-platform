- Added: `GET /api/v1/w/{workspace}/pipelines/{pipeline}/copies` lists the copies of a pipeline that you may see, and
  `POST /api/v1/w/{workspace}/pipelines/{copy}:extend` keeps a copy 14 more days, never past 90 days after it was made.
  A copy ends by itself 14 days after its last update: from then on it starts no run, a run that has not started is
  cancelled, and once a run under way is over the pipeline and the schemas made for it go to the trash together, with
  everything in those schemas, also what somebody else put there. A restore within 7 days brings back the pipeline, the
  schemas and the tables, views and volumes in them. What has no trash is deleted for good: registrations of external
  tables (their files stay), models, MCP services, spaces and secrets. After 7 days only a new copy can be made.
- Added: `POST /api/v1/w/{workspace}/pipelines/{pipeline}:copy` with `{"isolate": "per-user"}` makes your own copy of a
  pipeline to test a change in: a pipeline named after you, with its own schemas and folder and its triggers paused. It
  builds the datasets that differ from production and everything that reads them, and reads the rest from production
  with your rights. `select` chooses datasets, `full` builds all, `sample` reads a part of each production table. A
  second call answers the copy you have. A copy that was deleted comes back instead; if it was paused or
  has triggers, it stays paused until somebody resumes it after its next deploy. It needs the right to change the
  pipeline, because a copy shows its files. A deploy makes the copy's schemas only where both the person who deploys and
  the copy's owner may create them. An engine that cannot deploy pipelines answers `409`.
- Added: `GET /api/v1/w/{workspace}/pipelines/{copy}/diff` shows what a copy changed against production: the datasets,
  their columns, and the row counts where you may read all rows of both tables. It lists only datasets you may read and
  always says so, never shows values, and says when production was deployed again since the copy was made.
- Added: `copy` on a pipeline, with what it is a copy of, its kind and its end date, and the audit actions `pipeline.copy`,
  `pipeline.copy_extend` and `pipeline.copy_expire`.
- Upgrade: a migration adds columns to `pipelines`, `pipeline_datasets` and `schemas`; nothing to do.
