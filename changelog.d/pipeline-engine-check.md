- Added: `POST /api/v1/w/{ws}/computes/{compute}:check-pipelines` tells for each deployed pipeline of a compute whether it
  still fits the compute's engine. It needs MANAGE on the compute and lists the pipelines that the caller may see.
- Changed: before a compute switches to a new member that was started beside the serving one, its deployed pipelines are
  checked on the new engine. A pipeline with a dataset that needs a decision then starts no run on that engine version
  until it is deployed again; its runs fail with `KRISHIV_PIPELINE_STATE_DECISION_REQUIRED`. The check never stops the switch,
  and waits at most two minutes.
- Upgrade: the migration `20270101140000_pipeline_engine_checks` adds a table. There is nothing to do.
