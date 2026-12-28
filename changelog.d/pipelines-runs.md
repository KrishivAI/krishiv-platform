- Added: a pipeline runs: `POST /api/v1/w/{workspace}/pipelines/{pipeline}:run` asks for a run, `:stop` ends the active
  one, and `/updates` lists the runs with the state of each dataset. A pipeline has one active run; a request made
  before it starts joins it. It needs an engine with the pipeline calls.
- Added: `:pause` cancels the waiting run of a pipeline and starts no more until `:resume`; the run under way goes to its
  end. A deployed pipeline has a `state`.
- Added: triggers start the runs of a pipeline: `PUT /triggers` sets them and `GET` shows them. One is a cron schedule,
  or a target lag that keeps the data no older than a number of seconds. The runs run as the pipeline's owner.
- Added: `/events` lists what happened in the runs of a pipeline, and `/graph` shows its datasets and what they read.
- Added: a full refresh of a streaming table can lose rows that its sources no longer have, so `:run` refuses it with
  `KRISHIV_PIPELINE_FULL_REFRESH_MAY_LOSE_DATA` until `confirm_data_loss` names the table too. Once an
  engine reports why it chose a full refresh by itself, that is a `full_refresh` event with the reason; none does yet.
- Added: runs and their events are kept for 30 days. The last run of a pipeline stays longer, and so does the
  last completed run that was of all its datasets together.
- Changed: a row filter or a column mask that would newly reach a source of a pipeline's dataset is refused with
  `KRISHIV_POLICY_HAS_DEPENDENT_DATASETS`.
- Changed: a pipeline with a run under way cannot be deleted.
- Upgrade: the migration `20261227180000_pipelines_runs` adds the tables of the runs and a
  `connection_id` column to `dataset_sources`, and `20261227210100_pipelines_triggers` adds that of the
  triggers and a column to `updates`; `20261227210110_updates_ended_idx` builds an index while runs go on being
  written. Nothing to do.
