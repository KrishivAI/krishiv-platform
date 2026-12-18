# Journey tests (platform 0.2)

One file per journey: numbered steps, each naming the PR that makes it pass. Each step is an `#[ignore]`d test; the
PR that brings the step fills its body and removes the `#[ignore]`. They run on the shared test stack (Postgres and
MinIO; the `KRISHIV_PLATFORM_TEST_DATABASE_URL` and `KRISHIV_PLATFORM_TEST_S3_*` variables the test kit reads).

```sh
cargo nextest run -p platformd --test journeys --run-ignored all --no-fail-fast   # every skeleton fails: that is the todo list
```

A failing step is an issue for the owner of the PR in its row.

## J23 Automation (checkpoint Sat 01-02; Sat 01-09 if JB-1 is late)

| # | Step | PR that makes it pass |
|---|---|---|
| 1 | A service identity gets a token the API accepts | ID-1 |
| 2 | The Python SDK lists the workspaces with that token | SD-1 |
| 3 | A SQL job with a cron schedule is created through the SDK | JB-1 |
| 4 | A manual run succeeds; history and logs are readable | JB-1 |
| 5 | A failing task retries, then a repair run fixes it | JB-1 |
| 6 | A job that keeps failing pauses itself | JB-1 (CG-2) |
| 7 | Every run is audited as the service identity | JB-1 with ID-1 |
| 8 | A webhook receives the run event, signed | SD-1 |
| 9 | Terraform creates the job; a second plan is empty | SD-1 |
| 10 | A deprecated route answers with Deprecation and Sunset headers | SD-1 (AO1-8) |

## J17 Recover and branch (checkpoint Sat 01-16)

| # | Step | PR that makes it pass |
|---|---|---|
| 1 | A dropped table is listed as dropped, with its id | CR-1 |
| 2 | UNDROP with the id brings back data and grants | CR-1 |
| 3 | UNDROP onto a reused name is refused naming the conflict | CR-1 |
| 4 | PURGE removes it for good; the audit says who | CR-1 |
| 5 | The sweeper purges after the retention | CR-1 |
| 6 | A branch of a table is created in under 5 s; storage grows by metadata only | CR-2 |
| 7 | A write on the branch leaves main untouched | CR-2 |
| 8 | `krishiv dev` and `test` run on a branch the catalog shows | cli branches |
| 9 | The catalog page lists a dropped table and restores it | PG-1 |
| 10 | The catalog page shows a branch and its base | ui-catalog (T13 branch pages, after CR-2) |
| 11 | Deleting a branch frees what only it wrote | CR-2 |

The steps are a first reading of the 0.2 topics: the owner of each PR confirms or corrects its rows.
