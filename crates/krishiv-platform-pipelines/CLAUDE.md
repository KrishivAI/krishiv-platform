# krishiv-platform-pipelines

Layer 3 module crate: pipelines as records of a workspace, their files, versions, storage folders and rights. No edge
to another layer-3 crate: where a pipeline may keep its state comes through the trait in `seams.rs`, given when
`platformd` is composed. The tables are the store's migrations `pipelines_core`,
`pipelines_deploy`, `pipelines_runs`, `pipelines_views` and `cdc_streams`.

The crate never runs Python and never reads the engine's state. It checks the project file (`spark-pipeline.yml`) for
its form only; what the SQL and Python files mean is the engine's to say when the pipeline is deployed.

## Layout
- `src/lib.rs`: the rows whose owner this crate keeps, and what it gives to `platformd`.
- `src/api.rs`: the bodies of the API.
- `src/routes.rs`: the route entries and their handlers.
- `src/pipelines.rs`: create, read, list, change, delete and restore. Locks are taken in one order: the pipeline's row,
  the workspace, the organization's storage folders.
- `src/project.rs`: the rules on files and on the project file.
- `src/storage.rs`: a storage address in one written form, and which folders overlap.
- `src/plan.rs`: the check of a version (dry run), what the platform refuses of it, and the decisions it needs.
- `src/deploy.rs`: the five steps of a deploy and `:resume-deploy`.
- `src/settle.rs`: what became of an open deploy, from the engine's live version.
- `src/sweeper.rs`: ends the deploys whose process is gone.
- `src/runs.rs`: ask for a run, stop it, and read what the runs did. A run is a job run of the pipeline's hidden job.
- `src/pause.rs`: pause and resume. A paused pipeline starts no run; every way to start one asks `may_start`.
- `src/events.rs`: the event log of the runs, and the removal of old runs and events.
- `src/graph.rs`: the graph of the live version, as the caller may see it.
- `src/advance.rs`: carries a run out, one step for each time the job run's task asks.
- `src/run_state.rs`: what a run is asked to compute, and what the engine's words about it mean.
- `src/asks.rs`: the stored starts of a run: each has a number that only grows, and only the newest may commit.
- `src/left.rs`: ends the runs whose job run is over and that nothing carries on.
- `src/lease.rs`: which process carries on a continuous pipeline: claim, renew, give back, and the check in a write.
- `src/supervisor.rs`: starts and carries on the runs of continuous pipelines, and starts them again after a failure.
- `src/datasets.rs`: the rows of a pipeline's views and streaming tables, and the hold that keeps two runs off one.
- `src/dataset_state.rs`: the one word a dataset's state is told in.
- `src/dataset_pages.rs`: the routes that tell a dataset's state, refreshes and use, and who may read them.
- `src/dataset_use.rs`: the daily count of a dataset's reads and refresh compute, from the query history.
- `src/seams.rs`: what the crate asks of other modules: storage, the engine, sources and tables.
- `src/rewrite/`: the definition of a pipeline's copy, from the registered graph. `mod.rs`: the commands and what each
  dataset reads; `plan.rs`: one flow's plan; `text.rs`: SQL text and the trait of its parser; `names.rs`: what a name
  means; `shape.rs`: the plan's messages field by field, where a field that is not listed is refused; `wire.rs`:
  protobuf bytes. `tests.rs` has a small parser of its own: it tests the change, not how Spark's SQL is parsed.
- `src/slot_plan.rs`: the replication slots a version needs, what a deploy would do about them and the confirmations.
- `src/slot_seams.rs`: the trait `Slots`, what the crate asks of whoever keeps the slots (`platformd` joins the catalog).
- `src/streams.rs`: the rows and states of the streams, and the events of each change.
- `src/stream_start.rs`: the slots and streams that a run starts with. `src/stream_report.rs`: what a run said of them.
- `src/resync.rs`: detach a table, and sync one again in two steps.
- `src/stream_routes.rs`: the route entries of streams. `src/stream_pages.rs`: their reads and who may see them.
- `src/checks.rs`: small checks of requests, and errors.
- `src/record.rs`: who did what, for the audit trail.
- `tests/pipelines.rs`: the API over a real Postgres; `tests/common/mod.rs` is its set-up.
- `tests/deploy.rs`: deploys and the sweeper, with a fake engine and catalog.
- `tests/runs.rs`: runs over a real Postgres, with a scripted engine, job queue and lineage.
  `tests/runs/asks.rs`: the stored starts; `tests/runs/supervisor.rs`: continuous pipelines;
  `tests/runs/streams.rs`: slots and streams over runs, with a fake `Slots`.
- `tests/stream_engine.rs`: the fake engine of continuous runs (`tests/common/stream_engine.rs`): lost answers, late starts, refusals, writer tokens, and whether two runs could have committed.
- `tests/dataset_pages.rs`: the dataset routes, their rights and the daily count.

## Rules
- A version never changes after it is saved. A file is kept once per workspace, by the SHA-256 of its bytes.
- A deleted pipeline keeps its files and its storage folder, so that a restore finds the same state.
- A change and its audit record are one transaction. A refusal is recorded too. What a run's own steps write about the
  run (its state, its datasets, its check counts) is run history, not a change that a person made: no audit record.
- One deploy of a pipeline at a time, under the session lock. The holder asks the lock before each step that must not
  run twice: a lost connection is a lost lock.
- A deploy supersedes the open one, which opens again where the new one ends before the engine has it.
- A deletion takes the deploy lock too, so it is refused while a deploy runs.
- The engine is asked to deploy only after step 2 is written, and never by the sweeper or by a resume.
- A deploy whose outcome cannot be proved is `diverged`: a person decides, the platform does not guess.
