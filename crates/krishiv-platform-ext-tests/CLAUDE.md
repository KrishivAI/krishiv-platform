# krishiv-platform-ext-tests

Layer 2 (TA3.7): the suites every implementation of a `krishiv-platform-ext` extension point passes, in the core and
in the closed repository. Library code returns `SuiteFailure`, never panics; a caller's test asserts `Ok`.
Design: the secrets' store design note in the maintainers' notes (the root key suite and its provider tests).

## Layout
- `src/lib.rs`: the crate doc, `ensure`, re-exports. `src/suite.rs`, `src/minio.rs`, `src/http.rs`: the
  `StorageBackend` suite and the MinIO isolation tests (a missing MinIO is a failure, never a skip).
- `src/root_key.rs`: `root_key_suite` (round trip, AAD change, wrapped bytes changed, another ref), `expect_root_error`
  (the caller puts its root into the refused or unavailable state first), `SuiteFailure`.
- `tests/doubles.rs`: two in-memory doubles that pass the suite (bytes AAD with a 200-byte `Wrapped`; map AAD with
  the `krishiv-aad` rule, where an extra or missing entry is `NotOpened`) and one that must fail it.
- `tests/plugin/`: a test plug-in of `platformd` (`notes.rs`, its table in `migrations/`) and its tests: the suite,
  the upgrade of a database in use, isolation, purge, restore, the document. Only its tests depend on `platformd`.
