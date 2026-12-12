# Iceberg REST catalog conformance suite (CT-T10)

The SK3 spike's suite, moved here to run against the platform catalog (row CT-T10). Plain pytest against a catalog's
address: `tests/rest.py` speaks the REST protocol directly (one method per operation of `apache/iceberg`
`open-api/rest-catalog-open-api.yaml`, 35 operations); `tests/test_pyiceberg_client.py` repeats the core path through
PyIceberg. Each test carries `@pytest.mark.ops(...)`; the run ends with an operation-coverage section and a JSON
report (`report/coverage.json`, moved with `CONFORMANCE_REPORT`). Operations the server does not advertise in its
config `endpoints` are skipped.

A difference from Lakekeeper v0.15.1 is our bug until shown otherwise.

## Run

Against the platform catalog (a Postgres the database tests may use; see CONTRIBUTING.md):

```sh
KRISHIV_PLATFORM_TEST_DATABASE_URL=postgres://... ./run.sh        # extra arguments go to pytest
```

`run.sh` builds and starts the catalog crate's `conformance_server` example (the Iceberg routes on a fresh test
database with workspace `Acme` and its catalogs, a gate that grants every verb, one signed-in caller), runs the
suite against `http://<addr>/iceberg` with warehouse `Acme/Acme` and stops the server. `platformd` does not mount the
router yet (it waits on the gate over the decision function, ID1-6); the runner points at `platformd` once it does.

Against any other catalog:

```sh
uv sync
CATALOG_URI=http://127.0.0.1:8181/catalog CATALOG_WAREHOUSE=<warehouse> S3_ENDPOINT=http://127.0.0.1:9000 uv run pytest
```

`CATALOG_TOKEN` adds a bearer token.

## Status

This is catalog row **CT-T10a**: the suite and its runner, with PyIceberg and raw REST as clients. Row
**CT-T10b** follows after CT-T4 and CT-T3b part 2. It adds the CI job (a Postgres service, plus MinIO for the
PyIceberg write and the vended keys) and Spark (Iceberg runtime) and our engine as clients.

A call to an operation the server does not advertise skips its test (`rest.py` checks every request method, setup
calls included). A skipped test counts as neither passing nor failing in the coverage section. **So that a skip
cannot hide a regression**, `run.sh` passes `expected/krishiv.txt` (`CONFORMANCE_EXPECTED`). The run fails when an
operation listed there is not exercised by passing tests only. The list holds what main serves (11 operations
today). The PR that serves an operation adds it. The file is read before any test runs, so an unknown operation
name stops the run at once. For a subset run (`-k`, `-m`, a node id) switch the gate off with an empty value:
`CONFORMANCE_EXPECTED= ./run.sh -k test_x` (unset takes `expected/krishiv.txt`).

Against main, every operation in `expected/krishiv.txt` passes. Table load, create, register and commit are not served yet,
so their tests skip. On `p1/cat-b6-create-load`, 25 tests pass and 2 fail as expected:
`test_vended_credentials_on_load` (no vended keys before CT-T3b part 2) and `test_register_table_from_metadata` (a managed
catalog refuses `registerTable` with `KRISHIV_REGISTER_NOT_ALLOWED`, a decision of the catalog; the test stays as the client
view of the difference).

Without `S3_ENDPOINT`, `run.sh` points PyIceberg at a closed local port and skips the write test
(`CONFORMANCE_NO_STORE`). Set `S3_ENDPOINT` to a store the catalog's keys are good for to run that test.

Scope items still waiting on a row ("Conformance"):

| Item | Test | Waits on |
|---|---|---|
| Conditional load (`If-None-Match`, `304`; EN-C4) | `test_conditional_load` | CT-T4 serving `loadTable` |
| Drop and purge (the table is gone; files not checked, a purge may be later) | `test_drop_with_purge` | CT-T4 serving `createTable` |
| Vended keys on load | `test_vended_credentials_on_load`, `test_load_credentials` | CT-T3b part 2 |
| A write through vended keys | `test_append_and_read_back` (asserts the keys come from the load) | CT-T3b part 2 and MinIO (CT-T10b) |
| Spark and engine clients | none yet | CT-T10b |
