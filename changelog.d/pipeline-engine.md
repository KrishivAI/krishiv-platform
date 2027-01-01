- Changed: on an installation with computes, the check and the deploy of a pipeline ask the engine of the pipeline's
  compute, as the caller. A deploy is still refused with `KRISHIV_PIPELINE_DEPLOY_UNAVAILABLE`, and the answer names what
  the engine does not say yet.
- Added: `KRISHIV_COMPUTES_LOCAL_ENGINE_PIPELINES`, off by default. Set it to `true` with an engine of 0.4.0 or later on
  a storage root that is a folder; without it, that engine refuses to check a pipeline.
- Changed: the check of a pipeline needs the tables of its datasets to exist in the workspace's catalog already, and
  `WRITE` on them. On a storage root in a bucket, members do not check pipelines yet.
- Upgrade: the migration `20261229150600_pipeline_checks` adds a table; nothing to do.
