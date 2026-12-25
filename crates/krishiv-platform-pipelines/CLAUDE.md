# krishiv-platform-pipelines

Layer 3 module crate: pipelines as records of a workspace, their files, versions, storage folders and rights. No edge
to another layer-3 crate: where a pipeline may keep its state comes through the trait in `seams.rs`, given when
`platformd` is composed. The tables are the store's migration `pipelines_core`.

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
- `src/seams.rs`: what the crate asks of other modules.
- `src/checks.rs`: small checks of requests, and errors.
- `src/record.rs`: who did what, for the audit trail.
- `tests/pipelines.rs`: the API over a real Postgres; `tests/common/mod.rs` is its set-up.

## Rules
- A version never changes after it is saved. A file is kept once per workspace, by the SHA-256 of its bytes.
- A deleted pipeline keeps its files and its storage folder, so that a restore finds the same state.
- A change and its audit record are one transaction. A refusal is recorded too.
