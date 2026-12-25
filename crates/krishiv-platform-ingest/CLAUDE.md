# krishiv-platform-ingest

Layer 3 module crate: the `ingest` task of a job. No edge to another layer-3 crate. Rules only for now: no store, no
engine, no network, and `krishiv-platform-jobs` does not know the task kind yet.

## Layout
- `src/definition.rs`: `IngestDefinition` (unknown keys refused), `check()` → every `Problem` at once with its JSON
  pointer. `merge`, `deletes` and `history` are read only to be refused with a reason.
- `src/overlap.rs`: `Overlap`, a time (`10m`) or a count.
- `src/load.rs`: `SourceKey` (what a stream is, with its table), the write key, `Position`, `Settings`, `Load` (the row of
  an issued load).
- `src/next.rs`: `next()`: from the table's snapshots, the issued loads and the definition to one `Step`.
  Its cases are `next_tests.rs`, played on a small table that treats a write key as the engine does.

## Rules
- Only the table's history says whether a load counts; a `Load` row says what it covers.
- A number is never used for two different loads: the engine takes a known key as success and writes nothing.
- When the position is not certain the stream stops with `Step::Ask`, never a load from the start.
- An `Answer` holds the `Question` that the user saw, and counts only while `next()` would ask exactly that.
