- Internal: the swap transaction of the Iceberg commit path: the flags checked
  again under row locks, the guarded pointer swap, a staged table's first commit, `commit_log`, the
  `table.committed` event and the schema's byte total; a refused commit's metadata file is recorded.
- Upgrade: a migration adds `commit_log`, `refused_commits` and `schema_byte_deltas`, and `schemas.schema_bytes`
  (0 for existing schemas). Nothing to do.
- Internal: the reader of Iceberg manifest lists and manifests for the commit path's location check (`catalog.md`
  ), bounded against a client's file; new dependency `flate2` (pure-Rust backend).
- Internal: `updateTable` refuses a commit to a table in a frozen personal schema
  at step 2 and again under the swap's schema locks, refuses a new metadata file above 32 MiB (`400`) before it is
  written, decodes the stored metadata and the manifests on the blocking pool with at most 8 commits checking at
  once, and records a metadata write that outlasts its 10 s bound (`KRISHIV_COMMIT_DEADLINE`).
