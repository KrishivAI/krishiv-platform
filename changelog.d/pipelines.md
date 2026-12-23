- Added: the API keeps pipelines: `/api/v1/w/{workspace}/pipelines` lists, makes, changes, deletes and brings back a
  pipeline, and `/versions` lists every definition it has had. A pipeline cannot be deployed or run yet.
- Upgrade: the migration `20261223180000_pipelines_core` adds the pipeline tables; nothing to do.
