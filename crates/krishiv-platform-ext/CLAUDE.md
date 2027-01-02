# krishiv-platform-ext

Layer 1 extension-point crate (TA3.7): the traits the closed repository implements, each with a suite in
`krishiv-platform-ext-tests`. **A public surface towards the closed repository**: a change adds the new item, moves
the callers, then removes the old one, never an edit in place. No store, no sqlx (`xtask/layers.toml`'s TA3.8 (c)
wall).

Design: the secrets' store design note in the maintainers' notes (the root key, associated data); the storage
spec for `storage`.

## Layout
- `src/lib.rs`: the crate doc and re-exports.
- `src/event_sink.rs`: `EventSink` (a boxed future, so it can be held as `dyn`), `EventSinkError`. A batch adds to
  what is held; repeats of an `event_id` are allowed. `StagingEventSink`: the open sink, one newline-JSON file a
  batch under `EVENT_STAGING_PREFIX`, folder roots only.
- `src/root_key.rs`: `RootKey` (`Send` futures, no `dyn`), `RootKeyRef` (`<provider>:<id>`), `Key32` (zeroized, no
  `Debug`/`Clone`), `Wrapped` (opaque bytes of any length), `RootKeyError` (`Unavailable`, `Refused`, `NotOpened`),
  `MAP_AAD_KEY` + `map_aad_value` (the one map entry a map-AAD key service gets).
- `src/storage/`: the `StorageBackend` trait, its types, the session-policy templates and the open `folder` backend (`folder/lock.rs`: one writer at a time in a folder; what took part in an exchange or a removal is unlinked only when known, else kept under `KEPT_PREFIX`, which the sweep leaves). A copy or removal with a `CopyDeadline` (the lease it runs under) writes nothing past it.
