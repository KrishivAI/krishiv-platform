- Added: `GET /api/v1/w/{workspace}/pipelines/{pipeline}/copies` lists the copies of a pipeline that you may see, and
  `POST /api/v1/w/{workspace}/pipelines/{copy}:extend` keeps a copy 14 more days, never past 90 days after it was made.
  A copy ends by itself 14 days after its last update: the pipeline and the schemas made for it go to the trash
  together, and a restore within 7 days brings both back. No route makes a copy yet.
- Added: `copy` on a pipeline, with what it is a copy of, its kind and its end date, and the audit actions
  `pipeline.copy_extend` and `pipeline.copy_expire`.
- Upgrade: a migration adds columns to `pipelines` and `schemas`; nothing to do.
