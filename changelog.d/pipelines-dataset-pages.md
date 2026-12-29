- Added: the state, the refreshes and the daily use of a materialized view or a streaming table of a pipeline, under
  `/api/v1/w/{ws}/datasets/{full_name}/`. The routes answer only where pipelines can be deployed. The use counts reads
  without the view's own refreshes, and leaves a number out when the engine did not say which tables a statement used.
- Added: two runs never refresh the same view or table at once; the later one waits with the reason `dataset_held`.
- Upgrade: a migration adds the tables `pipeline_datasets`, `dataset_holds` and `dataset_usage_daily`; nothing to do.
