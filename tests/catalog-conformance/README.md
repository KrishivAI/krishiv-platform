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
suite against `http://<addr>/iceberg` with warehouse `Acme/Acme` and stops the server. `platformd` serves the
same routes behind its own sign-in and access checks, which this server leaves out.

Against any other catalog:

```sh
uv sync
CATALOG_URI=http://127.0.0.1:8181/catalog CATALOG_WAREHOUSE=<warehouse> S3_ENDPOINT=http://127.0.0.1:9000 uv run pytest
```

`CATALOG_TOKEN` adds a bearer token.

The same three variables point the data plane's reader of outside Iceberg REST catalogs at a server over plain HTTP. Its
test makes a namespace, a table and a view there, then tests, lists and reads them:

```sh
CATALOG_URI=http://127.0.0.1:8181 cargo nextest run -p krishiv-dataplane --run-ignored only \
  -E 'test(a_real_server_is_tested_listed_and_read)'
```

`CONFORMANCE_READER=1 ./run.sh` runs it against the platform catalog after the suite. Nightly does so, and runs it
against Apache Iceberg's own test server as well.

## Status

This is catalog row **CT-T10a**: the suite and its runner, with PyIceberg and raw REST as clients.
Nightly's `catalog-conformance` job runs it. That job already starts MinIO, but does not pass it to the
suite. Row **CT-T10b** comes after CT-T3b part 2: it sets `S3_ENDPOINT` to that MinIO, for the PyIceberg write and the
vended keys, and adds Spark (Iceberg runtime) and our engine as clients.

A call to an operation the server does not advertise skips its test (`rest.py` checks every request method, setup
calls included). A skipped test counts as neither passing nor failing in the coverage section. **So that a skip
cannot hide a regression**, `run.sh` passes `expected/krishiv.txt` (`CONFORMANCE_EXPECTED`). The run fails when an
operation listed there is not exercised by passing tests only. The list holds what main serves. The PR
that serves an operation adds it. The file is read before any test runs, so an unknown operation name stops the run at
once. For a subset run (`-k`, `-m`, a node id) switch the gate off with an empty value:
`CONFORMANCE_EXPECTED= ./run.sh -k test_x` (unset takes `expected/krishiv.txt`).

Against main, every operation in `expected/krishiv.txt` passes and no test fails. A test of an operation that main does
not serve is skipped. That includes `test_vended_credentials_on_load`, which needs `loadCredentials` (CT-T3b part 2).
`test_register_table_from_metadata` is skipped as well: a managed catalog refuses `registerTable` with
`KRISHIV_REGISTER_NOT_ALLOWED`, by decision. Against a catalog that allows it, the test runs.

Without `S3_ENDPOINT`, `run.sh` points PyIceberg at a closed local port and skips the write test
(`CONFORMANCE_NO_STORE`). Set `S3_ENDPOINT` to a store the catalog's keys are good for to run that test.

Scope items still waiting on a row ("Conformance"):

| Item | Test | Waits on |
|---|---|---|
| Vended keys on load | `test_vended_credentials_on_load`, `test_load_credentials` | CT-T3b part 2 |
| A write through vended keys | `test_append_and_read_back` (asserts the keys come from the load) | CT-T3b part 2 and `S3_ENDPOINT` in the nightly job (CT-T10b) |
| Spark and engine clients | none yet | CT-T10b |
