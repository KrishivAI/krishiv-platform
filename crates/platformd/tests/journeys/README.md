# Journey tests (platform 0.2)

One file per journey: numbered steps, each naming the PR that makes it pass. Each step is an `#[ignore]`d test; the
PR that brings the step fills its body and removes the `#[ignore]`. They run on the shared test stack (Postgres and
MinIO; the `KRISHIV_PLATFORM_TEST_DATABASE_URL` and `KRISHIV_PLATFORM_TEST_S3_*` variables the test kit reads).

```sh
cargo nextest run -p platformd --test journeys --run-ignored all --no-fail-fast   # every skeleton fails: that is the todo list
```

Some steps already have their body. One without `#[ignore]` runs with the normal test run. One that stays ignored with
a reason saying which half runs passes today for that half, and stays ignored until the PR it names brings the rest.

Steps that run statements also need an engine: `KRISHIV_PLATFORM_TEST_ENGINE` is the path of a `krishiv` binary. They
stay ignored, because the normal test run has none, and pass with it:

```sh
KRISHIV_PLATFORM_TEST_ENGINE=/path/to/krishiv cargo nextest run -p platformd --test journeys --run-ignored all -E 'test(/j23_automation::s0[3-7]|j18_cost_control::s13/)'
```

Keep the default nextest profile for them: `--profile ci` ends a test after 60 seconds, and steps 4 to 6 can take longer.

A failing step is an issue for the owner of the PR in its row.

## J23 Automation (checkpoint Sat 01-02; Sat 01-09 if JB-1 is late)

| # | Step | PR that makes it pass |
|---|---|---|
| 1 | A service identity gets a token the API accepts | ID-1 (runs) |
| 2 | The Python SDK lists the workspaces with that token | SD-1 |
| 3 | A SQL job with a cron schedule is created through the SDK | JB-1 (passes through the API); SD-1 (the SDK) |
| 4 | A manual run succeeds; history and logs are readable | JB-1 |
| 5 | A failing task retries, then a repair run fixes it | JB-1 |
| 6 | A job that keeps failing pauses itself | JB-1 (CG-2) |
| 7 | Every run is audited as the service identity | JB-1 with ID-1 (a scheduled run is recorded as the scheduler's) |
| 8 | A webhook receives the run event, signed | SD-1 |
| 9 | Terraform creates the job; a second plan is empty | SD-1 |
| 10 | A deprecated route answers with Deprecation and Sunset headers | the first deprecated public route; the headers are tested in `krishiv-platform-api/tests/deprecation.rs` |

## J17 Recover and branch (checkpoint Sat 01-16)

| # | Step | PR that makes it pass |
|---|---|---|
| 1 | A dropped table is listed as dropped, with its id | CR-1 (runs) |
| 2 | UNDROP with the id brings back data and grants | needs an engine to read the rows back; step 3 checks the grants |
| 3 | UNDROP onto a reused name is refused as a name conflict, with the `as_name` hint | CR-1 (runs) |
| 4 | PURGE removes it for good; the audit says who | CR-1 (runs) |
| 5 | The sweeper purges after the retention | `platformd serve` purging a managed table's folder (#309 adds it) |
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

The J-DEV steps are the command line's. The upload, a plan and the reads of a target that the commands will call run today in a test without a number (`jdev_projects_as_code.rs`).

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

## J22 Agents as users (Sat 01-16)

| # | Step | PR that makes it pass |
|---|---|---|
| 1 | an agent identity gets a token; the MCP endpoint accepts it and lists its tools | AG-1 (with ID-1; runs) |
| 2 | the agent reads the catalog's context (tables, columns, comments) through the context tools | AG-1 (runs; a table without data, so its columns are not checked) |
| 3 | a tool call outside the agent's role is refused with the documented error | AG-1 (runs) |
| 4 | the agent's rate limit refuses the call past it and names the limit | AG-1: the limit is stored but not applied yet |
| 5 | the agent's budget limit stops further calls and says so | AG-1: the budget is stored but not applied yet |
| 6 | every tool call is in the audit log with the agent as actor and the person who owns it | AG-1 (runs for a statement; reads of the context are not recorded yet) |
| 7 | revoking the agent's token stops its next call | AG-1 (runs) |
| 8 | a statement the agent sends with its token to the statements API is attributed to it in the query history | RT-1 (needs an engine) |
| 9 | the console lists the agents with their limits and last call | AG-1 (runs; the last call is not shown yet) |
| 10 | a person without access to an agent gets not found | AG-1 (runs) |

## J13 Notebook (Sat 01-23)

| # | Step | PR that makes it pass |
|---|---|---|
| 1 | a notebook is created, renamed and listed in the workspace | NB-2 |
| 2 | a SQL cell runs as its own statement and shows a table when the answer has a schema | NB-2 |
| 3 | a Python cell runs in its kernel and a Markdown cell renders on the page | NB-2, JP-2 |
| 4 | autosave keeps an edit; a reload shows it; the versions list has it | NB-2 |
| 5 | outputs are per person: a second person opening the notebook sees none of the first one's | NB-2 |
| 6 | a parameter set on the notebook is used by a run of it | NB-2 |
| 7 | a cell's parse error is shown when the cell runs | NB-2 |
| 8 | the Git panel commits the notebook and shows the commit | JP-2 |
| 9 | a cell's statement goes through the router and shows in the query history | RT-1 |
| 10 | the kernel runs in a sandbox with no egress beyond the proxy | NB-1 |

## J15 Data in (Sat 01-23)

| # | Step | PR that makes it pass |
|---|---|---|
| 1 | a volume is created and an upload of a large file resumes after an interruption | DI-1 |
| 2 | the uploaded file is listed in the volume and readable by a statement | DI-1 |
| 3 | a Postgres password is stored in the secrets store and never returned by the API | CR-1 |
| 4 | an external Postgres is registered as a foreign catalog | DI-2 |
| 5 | browsing lists its schemas, tables and columns | DI-2 |
| 6 | statistics show the row counts the Postgres reports | DI-2 |
| 7 | DESCRIBE of a foreign table shows its columns and types | DI-2 |
| 8 | a query against a foreign table is refused with the documented not-yet-supported error | DI-2 |
| 9 | a metric view is created and read | DI-2 |
| 10 | the catalog pages show the volume, the foreign catalog and the metric view | PG-1 |

## J16 Governed access (Sat 01-23)

| # | Step | PR that makes it pass |
|---|---|---|
| 1 | a governed tag is created as a catalog object with an owner | ID-2 |
| 2 | a tag is put on a table and a column | ID-2 |
| 3 | a grant on a tag gives access to every object that carries it | ID-2 |
| 4 | removing the tag from an object removes the access it gave | ID-2 |
| 5 | a time-bound grant works until its end and not after | ID-1 |
| 6 | a person with no grant gets not found, not forbidden | ID-2 |
| 7 | the audit log has each tag and grant change with its actor | ID-2 |
| 8 | a token from GitHub is exchanged for a platform token with the mapped role | ID-2 |
| 9 | the console edits tags and time-bound grants | PG-2 |
| 10 | the console lists who can reach a table and through which grant | PG-2 |

## J18 Cost control (Sat 01-23)

| # | Step | PR that makes it pass |
|---|---|---|
| 1 | a statement with a query_tag appears in query history and billing with compute-seconds | CO-1 |
| 2 | an untagged statement is refused where the owner or team is required | CO-1 |
| 3 | a team budget is created with a limit and a webhook | CO-1 (runs; a budget takes no webhook yet) |
| 4 | a statement that ends past the budget triggers the alert and the webhook | CO-1 |
| 5 | the budget view shows spend against the limit per team | CO-1 |
| 6 | cost per run of a job is the sum of its statements | CO-1 |
| 7 | a budget scoped by a governed tag counts the statements on the tagged objects and alerts past its limit | CO-1 (tag scope follows ID-2) |
| 8 | the console shows cost per team and the budgets page | PG-2 |
| 9 | the budget alert's webhook payload is signed | CO-1 |
| 10 | a person outside the team cannot read its budget | CO-1 (runs) |
| 11 | a statement that runs past the compute's time_limit_seconds ends with KRISHIV_QUERY_TIMEOUT, and the compute reports the limit locked | RT2-d (needs an engine 0.3+ member in the journey stack) |
| 12 | statements past the compute's concurrency wait in its queue and start in turn; one past max_queued is refused with KRISHIV_RESOURCE_GROUP_QUEUE_FULL | RT2-d (needs an engine member in the journey stack) |
| 13 | a compute woken by a statement, then only browsed by a signed-in person while `platformd` probes its health, stays up for its idle timeout, then stops with IdleStop (no router in the stack, so no Connect client) | RT2-e, passes with an engine |
| 14 | SHOW and DESCRIBE statements alone do not keep a compute past its idle timeout, while a CACHE TABLE does | K2-E1 (engine: a query's kind) |

## J21 Operate (Sat 01-23)

| # | Step | PR that makes it pass |
|---|---|---|
| 1 | the health page lists each component with its state | OP-1 (runs) |
| 2 | the log level of one tenant is raised and lowered; only its lines change | OP-1 (needs an engine call not promised for 0.2) |
| 3 | a customer alert is created and fires when a compute stops | OP-1 |
| 4 | the diagnostic bundle downloads and holds no secret | OP-1 (needs an engine call not promised for 0.2) |
| 5 | a rules-first diagnosis of a failed query names its cause, whose problem it is and the next action | OP-1 |
| 6 | freshness of a table comes from its snapshot summaries without a scan | OP-2 |
| 7 | volume of a table comes from the Delta log or snapshot summary without a scan | OP-2 |
| 8 | a freshness rule fires its alert when a table goes stale | OP-2 |
| 9 | local usage counters show on the system page and nothing is sent out | OP-1 |
| 10 | a feature flag turned on for one workspace changes only that workspace | the product's first feature flag; the routes are tested in `tests/flag_routes.rs` |

## J-ADMIN Admin area (Sat 01-23)

| # | Step | PR that makes it pass |
|---|---|---|
| 1 | GET /api/v1/org/overview answers for an admin with the install's counts | done, A3: `the_overview_answers_an_administrator_and_refuses_a_person` in `tests/serve.rs` |
| 2 | an admin lands on Admin > Overview from the menu | done, A2: the console's `tests/frame.spec.ts` |
| 3 | the Admin entry is absent for a non-admin | done, A2: the console's `tests/frame.spec.ts` |
| 4 | a non-admin who opens /org gets not found | done, A2: the console's `tests/frame.spec.ts`; the API's 403 in `s04_a_person_at_org_gets_not_found` and `tests/serve.rs` |
| 5 | an admin invites a person from the admin area; the invitation is listed | A1b |
| 6 | an admin adds a team and puts the person in it | A1b |
| 7 | the Workspaces page refuses a second workspace; the Settings page renames the org | A4 |
| 8 | Admin > Feature flags turns a flag on for one workspace only | PG-2 |
| 9 | krishiv admin status prints the same counts as the overview | A3 |
| 10 | every admin action is in the audit log with its actor | OP-1 |

J14 is named "Scheduled job" in the jobs topic and "cost per run" in the cost topic: the steps cover both (steps 4 and 5 are the cost part).

J14 steps 8 to 10 need JB-2, planned to end about 01-18, after the journey's 01-16 checkpoint: the lead decides which of the two moves.

The steps are a first reading of the 0.2 topics: the owner of each PR confirms or corrects its rows.

## J24 Table from a file (UAT-2, merge 03-19)

Needs the load route (WR1-e2 part 2) and a way to create the volume the file is in.

| # | Step | PR that makes it pass |
|---|---|---|
| 1 | A preview of a CSV file in a volume answers its columns, their types and its first rows | WR1-e2 part 2 |
| 2 | A preview whose column holds a value that does not fit its type gives an example of it | WR1-e2 part 2 |
| 3 | A load creates the table with the file's rows and leaves one commit in its history | WR1-e2 part 2 |
| 4 | A second load adds rows to the table, matched by column name | WR1-e2 part 2 |
| 5 | A load of a file that changed after its preview is refused and writes nothing | WR1-e2 part 2 |
| 6 | The console leads from New and from a volume's file row to Table from a file and opens the new table | WR1-e2 part 2 |

## J25 Access requests (UAT-2, merge 03-19)

The pages are on main and nothing links to them while the server has no requests.

| # | Step | PR that makes it pass |
|---|---|---|
| 1 | A person who sees a table but may not read it asks for SELECT with a message | ACC-S |
| 2 | Asking again while the request is open changes it and keeps its id | ACC-S |
| 3 | Someone with MANAGE approves, and the person can then read the table | ACC-S |
| 4 | A declined request grants nothing, and a second decision is a conflict | ACC-S |
| 5 | A refused page offers the request, and the list shows it to both people | ACC-S |

## J26 Changed outside a project (UAT-2, merge 03-19)

The server answers the comparison and a target's page leads to it. The steps wait for the first kind of object that a
deployment can change; `krishiv-platform-projects/tests/route/drift.rs` tests the comparison with a test kind.

| # | Step | PR that makes it pass |
|---|---|---|
| 1 | Right after a deployment the comparison lists nothing | a deployable kind |
| 2 | A job edited in the workspace is listed with the deployed and the present value | a deployable kind |
| 3 | An object deleted outside the project is listed as deleted | a deployable kind |
| 4 | A secret field is marked hidden and carries no value | a deployable kind |
| 5 | A target's page leads to the changes, and from a row on to the job | a deployable kind |

## J27 Backups (UAT-2, merge 03-19)

Needs the backup worker and routes (BKP-S) and the host's `restore` command.

| # | Step | PR that makes it pass |
|---|---|---|
| 1 | An admin turns the schedule on with `If-Match`, and an unknown target is refused | BKP-S |
| 2 | A backup asked for now appears in the list and ends as complete | BKP-S |
| 3 | A second request while one runs is a conflict that names it | BKP-S |
| 4 | The host's restore command brings the install back from the backup | BKP-S |
| 5 | System health leads to Backups, which lists the backup and shows the restore command | BKP-S |

## J28 Approvals (UAT-2, merge 03-19)

The routes (#202) and the page (#238) are on main. UAT-2 writes the bodies of these steps.

| # | Step | PR that makes it pass |
|---|---|---|
| 1 | An agent's call that needs approval files a proposal and changes nothing | UAT-2 |
| 2 | Reading the proposal answers the exact arguments of the call | UAT-2 |
| 3 | An agent or service principal is refused when it accepts or rejects | UAT-2 |
| 4 | A person's approval runs the change once, and the audit log names the person and the agent | UAT-2 |
| 5 | A rejected proposal changes nothing, and a later decision is refused | UAT-2 |
| 6 | The console lists what waits, shows what would run and asks before it approves | UAT-2 |
