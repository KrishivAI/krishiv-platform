- Added: the API checks and deploys a pipeline: `:validate`, `:deploy`, `:resume-deploy` and `/plan`. An installation
  without an engine that takes pipelines answers `KRISHIV_PIPELINE_DEPLOY_UNAVAILABLE`.
- Upgrade: the migration `20261225011100_pipelines_deploy` adds the deploy's columns and tables; nothing to do.
