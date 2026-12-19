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

## J20 Kubernetes (checkpoint Sat 01-09)

| # | Step | PR that makes it pass |
|---|---|---|
| 1 | the Helm chart installs platformd and the router; both pods are ready and /readyz answers | KB-1 |
| 2 | a compute created through the API is a pod of the `kubernetes` backend, labelled with org, workspace and owner | KB-1 |
| 3 | a statement sent through the router reaches that compute and answers | RT-1 |
| 4 | the org quota refuses a compute past its limit naming the quota; nothing is created | KB-1 |
| 5 | a workload profile sets the pod's resources; the pod carries them | KB-1 |
| 6 | a compute policy refuses a disallowed setting; the compliance scan lists the offending compute | KB-1 |
| 7 | drain-and-replace upgrade: new statements are served by the new compute while the old one drains | KB-1 |
| 8 | one router pod is killed; statements keep succeeding through the others | KB-1 |
| 9 | a crashed compute pod shows on the health page and raises the alert | OP-1 |
| 10 | helm uninstall leaves no pod, volume claim or secret of the platform behind | KB-1 |

## J-DEV (checkpoint Sat 01-16)

| # | Step | PR that makes it pass |
|---|---|---|
| 1 | `krishiv init` writes a project with krishiv.yaml and a sample test | cli |
| 2 | `krishiv dev` runs the project against a local engine and answers its sample query | cli |
| 3 | `krishiv test` passes the sample test and fails a broken one with the failing statement named | cli |
| 4 | `krishiv plan -t <target>` against an empty target lists every object it would create | cli |
| 5 | `krishiv deploy -t <target>` creates the project's job; the job exists in the API | cli, JB-1 |
| 6 | the same deploy creates the dashboard declared in krishiv.yaml | cli, DB-1 |
| 7 | a second plan shows no change | cli |
| 8 | the console's run view shows the deployed job's run | JP-1 |
| 9 | after a change and a deploy, `krishiv rollback` restores the previous definition | cli |
| 10 | `krishiv dev` and `krishiv test` on a branch change nothing in main and the branch is deleted after | cli branches |

## J14 Scheduled job (checkpoint Sat 01-16)

| # | Step | PR that makes it pass |
|---|---|---|
| 1 | the jobs list shows the job with its schedule and next run time | JP-1 |
| 2 | the scheduler starts a run at the cron time (the test moves the clock, it does not wait) | JB-1 |
| 3 | the run detail lists the tasks with state, duration and log | JP-1 |
| 4 | each run shows its compute-seconds and its query_tag | CO-1 |
| 5 | the cost of the run is attributed to the owning team in the billing view | CO-1 |
| 6 | two runs are compared side by side | JP-1 |
| 7 | a running run is cancelled; its task stops and the run says cancelled | JP-1 |
| 8 | a finished run is replayed with the same parameters | JB-2 |
| 9 | a backfill over three dates creates three runs, each with its date parameter | JB-2 |
| 10 | a failed run sends its notification to the configured webhook | JB-2 |

## J19 Dashboards (checkpoint Sat 01-16)

| # | Step | PR that makes it pass |
|---|---|---|
| 1 | a dashboard declared in krishiv.yaml is created by a deploy and listed | DB-1 |
| 2 | the dashboard renders its panels from their queries | DB-2 |
| 3 | a time range and a variable change every panel that uses them | DB-2 |
| 4 | an edit saves a new version; the history lists both with their authors | DB-1 |
| 5 | the diff between two versions shows the changed query | DB-1 |
| 6 | restoring the first version brings its definition back as a new version | DB-1 |
| 7 | an alert on a query result fires when the result crosses its line | DB-1 |
| 8 | the fired alert posts to its webhook | JB-2 |
| 9 | the History panel is on a dashboard, a query and an alert | DB-2 |
| 10 | Grafana reads the platform through its Flight SQL data source | DB-1 |
| 11 | a person without access to the dashboard gets not found | DB-1 |

J14 is named "Scheduled job" in the jobs topic and "cost per run" in the cost topic: the steps cover both (steps 4 and 5 are the cost part).

J14 steps 8 to 10 need JB-2, planned to end about 01-18, after the journey's 01-16 checkpoint: the lead decides which of the two moves.

The steps are a first reading of the 0.2 topics: the owner of each PR confirms or corrects its rows.
