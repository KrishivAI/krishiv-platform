- Added: a row filter or a column mask that newly reaches a table which a pipeline's view reads blocks that view, until
  someone with `MANAGE` on the table releases it with a reason. Only those who may read all of the source still read a
  blocked view, and a run that was under way commits nothing.
- Added: `POST /api/v1/w/{workspace}/tags/{tag}/affected-views` tells which views a policy or a tag would block,
  `GET /api/v1/w/{workspace}/policy-blocks` lists the open blocks of a source and `/policy-blocks:release` ends one.
- Added: `GET /api/v1/w/{workspace}/datasets` lists the materialized views and streaming tables of the pipelines. The
  console has a page for them, warns before a policy or a tag blocks a view, and has **Release** on a blocked one.
- Upgrade: the migration `20270101140010_pipeline_policy_blocks` adds a column each to `dataset_sources`,
  `pipeline_datasets` and `pipelines`, and an index. A policy or a tag that would reach a source of a pipeline made with a
  development version before 0.2 is refused with `KRISHIV_POLICY_HAS_DEPENDENT_DATASETS`. Delete such a pipeline with
  its tables, renamed ones too, and make it again.
