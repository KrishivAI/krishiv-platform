---
description: "Run a dbt project of a volume as a task of a job: what it needs, what dbt gets, its limits, and what is not there yet."
---
# dbt tasks

> **Draft.** dbt cannot build models in the platform's catalogs yet: it waits for engine 0.4.0, which creates, replaces and
> merges tables there. A whole `dbt build` has not been tested with the platform before that.

A `dbt` task runs a [dbt](https://www.getdbt.com) project that lies in a volume. dbt itself runs in a sandbox of its own
and sends its statements to the task's compute. Create the task in the console's job form or through the API:

```json
{
  "key": "models",
  "kind": "dbt",
  "dbt": {
    "project": "/Volumes/main/etl/shop",
    "command": "build",
    "select": "tag:daily",
    "target_schema": "marts",
    "vars": { "day": "{{ day }}" }
  }
}
```

Here `day` is a parameter of the job.

| Field | |
|---|---|
| `project` | The folder of the volume that holds `dbt_project.yml`: `/Volumes/<catalog>/<schema>/<volume>/<folder>` or `vol://<catalog>.<schema>.<volume>/<folder>`. |
| `command` | `build` (the default), `run`, `test`, `seed` or `snapshot`. |
| `select`, `exclude` | dbt's `--select` and `--exclude`, 8 KiB each at most. A word cannot start with `-`. |
| `full_refresh` | `true` builds incremental models and seeds anew. For `build`, `run` and `seed`. |
| `target_schema` | Where a model goes that the project places in no schema. |
| `target_catalog` | The same for the catalog. The compute's default when absent. |
| `vars` | dbt's variables, 64 KiB at most as JSON. See [Variables](#variables). |
| `threads` | How many models run at once, 1 to 16. 4 when absent. |

`target_schema` is a default and not a limit: a project can name other schemas. The permissions of the identity the job
runs as decide where dbt can write.

## What an admin sets up

- Sandboxes, see [Sandboxes](../sandboxes/index.md). Without them the task fails with `KRISHIV_JOB_SANDBOX_REFUSED`.
- An image with Python, dbt and the Krishiv adapter for dbt in it, for the workspace or for the install. The `local`
  backend uses the Python of the machine. The platform has no such image of its own yet.
- For a project with a `packages.yml` or `dependencies.yml`: the hosts its packages come from, in the workspace's
  setting [`package_hosts`](../sandboxes/network.md#package-hosts). None are listed by default. While `kernel_internet` is
  `false`, `kernel_internet.hosts` must allow them too. A project whose `dbt_packages/` folder is in the volume needs none,
  because nothing is installed then.

## What runs

- The project is copied into the sandbox when the attempt starts, as the identity the job runs as. That identity needs
  `READ` on the volume. dbt writes nothing back to the volume.
- A project has at most 2,000 files and about 31 MiB. `target/`, `logs/`, `.git/` and `.venv/` at its top are left out and
  do not count.
- The platform writes dbt's profile. A `profiles.yml` at the top of the project is not used, and neither is the
  `profile:` of `dbt_project.yml`.
- dbt signs in to the compute with a token of the identity the job runs as. The project's own code can read it, as it can
  in any dbt project: run only projects you trust with that identity's rights.
- **An attempt runs at most 15 minutes**, because that token lasts so long. This is also the time limit when the task sets
  none, and a longer one cannot be saved. Split a longer project into several tasks with `select`.
- The adapter turns ANSI mode off in its sessions, so a failed cast gives `NULL` where a SQL task may stop with an error.
- A seed is sent as SQL text, so the compute's limit for one statement (`krishiv.flightSql.maxStatementBytes`) limits its
  size.

## Variables

`{{ name }}` in a string of `vars` becomes the run's parameter of that name. A value is put in as text: it cannot add a
variable or an option. When the run has no such parameter, the attempt fails with `KRISHIV_DBT_ARGUMENT_REFUSED`.

A backfill sets `run.date`, `run.start` and `run.end`. A scheduled run and **Run now** do not: give the job a parameter with
the name you use, and a default.

Never put a password or a token in `vars`. Everybody who may read the job can read them.

## Success and logs

The attempt succeeds when dbt does. What dbt prints is in the task's log, see
[Output of a task](../sandboxes/index.md#output-of-a-task). A retry runs the whole selection again, so retries are 0 unless
you set them: a model that appends rows can append them twice.

| Error | Meaning |
|---|---|
| `KRISHIV_DBT_MODEL_FAILED` | A model, test, seed or snapshot failed. |
| `KRISHIV_DBT_PROJECT_INVALID` | dbt could not read the project, or it is not there or too large. |
| `KRISHIV_DBT_ARGUMENT_REFUSED` | A selection or a variable cannot be given to dbt. |
| `KRISHIV_DBT_PACKAGES_FAILED` | The project's packages could not be installed. Often a host is missing in `package_hosts`. |

The run page lists each model, test, seed and snapshot of an attempt, those that failed first, with its time and dbt's
message. For programs, `GET /api/v1/w/{ws}/runs/{run}/tasks/{task_key}/dbt-results` answers the same, with the number of
models, how many failed and the first that did. It reads the latest attempt, or the one named by `pass` and `attempt`.
Whoever may read the run may read it. Results over 10 MiB are not kept, and the log says so. They are removed with the task's log.

## Not there yet

- An image with dbt and the adapter from the platform.
- Projects of a Git folder.
- A repair that runs only the models that failed: a repair runs the whole task again.
- Checking a project before the job is saved.
- dbt as the nested task of a **For each** task.
- Python models whose table is already there: only their first build works.

dbt is a trademark of dbt Labs, Inc. Krishiv is not affiliated with or endorsed by dbt Labs.
