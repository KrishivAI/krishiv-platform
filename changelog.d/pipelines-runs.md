- Added: a pipeline runs: `POST /api/v1/w/{workspace}/pipelines/{pipeline}:run` asks for a run, `:stop` ends the active
  one, and `/updates` lists the runs with the state of each dataset. A pipeline has one active run; a request made
  before it starts joins it. It needs an engine with the pipeline calls.
- Added: `:pause` cancels the waiting run of a pipeline and starts no more until `:resume`; the run under way goes to its
  end. A deployed pipeline has a `state`.
- Added: `/events` lists what happened in the runs of a pipeline, and `/graph` shows its datasets and what they read.
- Changed: a row filter or a column mask that would newly reach a source of a pipeline's dataset is refused with
  `KRISHIV_POLICY_HAS_DEPENDENT_DATASETS`.
- Changed: a pipeline with a run under way cannot be deleted.
- Upgrade: the migration `20261225011750_pipelines_runs` adds the tables of the runs and a
  `connection_id` column to `dataset_sources`; nothing to do.
