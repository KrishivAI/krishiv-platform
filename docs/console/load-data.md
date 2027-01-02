---
description: "Make a table from a file or add its rows to one, connect to PostgreSQL databases outside the platform, and set up access to files in your own S3 buckets: what each needs, and what to do when a load stops."
---

# Load data

## Load a file into a table

**Load data** takes one CSV, JSON or Parquet file from a volume and makes a table of it. You choose the file, and then
check its rows and load it on one page. To add the rows to a table that exists, see [Appends](#appends).

There are two ways to start:

- On **Data**, choose **Add data**. The file goes into a volume; if there is none yet, make one with **New volume** on
  the **Files** tab.
- In a volume, choose **Load into a table** on a file's row. Files whose names end in `.csv`, `.tsv`, `.tab`, `.json`,
  `.jsonl`, `.ndjson`, `.parquet` or `.pq` have it.

### What you need

- **`READ`** on the volume. To upload the file from this page, `WRITE` on it too.
- **`CREATE TABLE`** on the schema the table goes in.
- **`USE`** on the catalogs and schemas of both.
- **The workspace role `operator` or `admin`.** Everybody else only reads, whatever their grants are.
- **A compute that you may use, and that can write.** Its engine is 0.4.0 or later, and it was restarted after the
  platform was upgraded. A compute on the `docker` backend cannot load a table.
- **An install that runs its computes on the platform's own machine** and keeps its tables and volumes in its own
  storage. On other installs a load answers "not found".

The [access model](../reference/identity/access.md#what-a-statement-may-do) explains roles, verbs and grants.

### 1. Choose the file

Type the volume's full name, for example `main.raw.landing`. Then do one of these:

- **Upload a file.** It goes to the volume's root under its own name, and can be up to 5 GB. If the root already has a
  file of that name, the upload is refused: rename your file, or use the one that is there. The console must be open at
  its `https` address.
- Under **Or a file already in the volume**, type the path of a file, for example `incoming/orders.csv`, and choose
  **Use this file**.

The console then reads the file's first 1,000 rows at once, on the compute chosen at the top of the console. So choose
the compute first. If it is stopped, the read starts it, and it is billed while it runs.

**Load into a table** in a volume opens the page with that file already chosen. Nothing is read until you choose **Read
the first 1,000 rows**.

### 2. Check the data

**Preview** shows up to 50 of the rows, with the type of each column under its name. No table is written yet.

The console guesses from the file's name how to read it. If the preview looks wrong, choose **Change columns**, change
the options, and then choose **Read again with these options**:

| Format | Options |
|---|---|
| CSV | **Separator**: comma, semicolon, tab or pipe. **Encoding**: UTF-8, ISO-8859-1 or UTF-16. Whether the first row holds the column names |
| JSON | One object on each line, or **One JSON document over many lines** |
| Parquet | None |

If the read fails, the console shows why. Correct the cause and read the file again.

**Change columns** also lets you choose another type for a column. Choose **Done** when the preview is right.

For a column of text, the console proposes another type when at least 95% of the values that are not empty fit it. Some
columns that look like numbers stay text, because a number would lose part of what is written: codes with leading
zeros, values with a leading `+`, and numbers with more digits than a `double` keeps.

Also check these:

- **Decimals are rounded.** A number with more decimal places than its column's type keeps is rounded, also in rows
  past the first 1,000.
- **A row can be very large.** The console says when at least one of the rows read is larger than 16 MiB.
- **Some columns are left out.** Binary columns and nested ones (structs, arrays and maps) cannot be loaded. The
  console names them.

#### Values that do not fit

If some of the rows read do not fit a column's type, the console shows an example and asks what to do:

| Choice | What happens |
|---|---|
| **Keep the column *type*; those *n* become empty** (for one value: **that one becomes empty**) | Values that do not fit become empty (`NULL`), in the whole file |
| **Make the column text** | Every value is kept as it is written |
| **Stop; I will fix the file** | Nothing is loaded. Upload the corrected file and read it again |

The types are checked against the rows that were read, and the whole file only when it is loaded. If a value further
down does not fit a column whose type you did not choose to keep, the load stops.

### 3. Load

Under **Where it goes**, check the catalog, schema and table, which the console fills in from the volume and the file's
name. Keep **Create a new table**. **Before you start** sums up the load: the file, the table, how many columns are
loaded, and the compute it runs on. Then choose **Create the table**.

When the load is done, **After the load** offers what usually comes next: **Query the table**, **Open the table**,
**Give access** and **Load another file**.

A table that has the name already is not replaced. Choose another name, or [add the rows to it](#appends).

The load takes the file as it was when you read it. If someone changes the file in between, nothing is loaded. Choose
**Read the file again** and check its columns.

### When a load does not finish

- **The load failed.** The console shows the reason. No new table is left behind. Correct the cause, and load the file
  again.
- **"It is not known whether the rows reached"** the table. The console lost the answer, and the load may have worked.
  Open the table and look at its [**History**](catalog.md#browse) before you do anything else, because a second load
  could add the rows twice. If the rows are not there, choose **Start over**.

## Appends

To add a file's rows to a table that exists, go through the same steps. Under **Where it goes**, name the table and
choose **Add the rows to an existing table**. Then choose **Add the rows**. You need `WRITE` on the table.
`CREATE TABLE` on its schema is not needed.

- **Columns are matched by name**, not by their order in the file.
- **Rows are only added.** The rows in the table stay as they are. The page cannot replace a table's rows.
- **Loading the same file twice adds its rows twice.** The table's **History** shows each commit, so look there if you
  are not sure whether a file is in.

## Load through the API

A program loads a file with the same three modes: `preview` reads the first rows, `create` makes a table, and `append`
adds the rows to a table that is there.

### Before you load a file

The file must be in a managed volume, see [Files in a volume](catalog.md#files-in-a-volume). The install must keep its
tables and volumes in its own storage, and its computes must run on the platform's own machine. On other installs the
API has no `table-loads` routes.

| You need | On |
|---|---|
| `READ` | the volume |
| `RUN` | the compute that reads the file |
| `CREATE TABLE` | the schema, to create a table |
| `WRITE` | the table, to add rows to it |

A load starts the compute if it is stopped, and the compute is billed while it runs.

### Preview the file

A preview reads the first 1,000 rows and writes nothing. Send the file's path and version. The file's version list,
`GET /api/v1/w/{ws}/volumes/{vol}/files/{path}/versions`, names the versions.

```http
POST /api/v1/w/{ws}/table-loads
Idempotency-Key: people-preview-1
Content-Type: application/json

{
  "mode": "preview",
  "compute": "default",
  "source": {"volume": "vol_...", "path": "in/people.csv", "version": "s1"},
  "format": {"type": "csv"}
}
```

Every load needs an `Idempotency-Key`. If you send the same request again with the same key, you get the first answer
and the file is not loaded twice.

The answer is `202` with an operation. Read the operation until it ends, then read the rows:

```http
GET /api/v1/w/{ws}/table-loads/{operation}/preview
```

The rows come with the columns' names and types. Only the person who asked for a preview can read it.

#### File formats

| `format.type` | Options |
|---|---|
| `csv` | `header`: the first line holds the names (`true`). `separator`: one character (`,`). `encoding`: `utf8`, `latin1` or `utf16` (`utf8`). `multi_line`: a quoted value may hold a line break (`false`) |
| `json` | `multi_line`: `false` for one object on each line, `true` for one document (`false`) |
| `parquet` | none |

The value in brackets is used when you leave the option out.

### Create a table from the file

Name the table and list the columns to load. Columns are matched to the file by name. A column of the file that you do
not list is left out.

```json
{
  "mode": "create",
  "compute": "default",
  "source": {"volume": "vol_...", "path": "in/people.csv", "version": "s1"},
  "format": {"type": "csv"},
  "target": {"catalog": "main", "schema": "sales", "table": "people"},
  "columns": [
    {"name": "id", "type": "bigint"},
    {"name": "joined", "type": "date", "misfit": "empty"}
  ]
}
```

- The types are `string`, `bigint`, `int`, `double`, `boolean`, `date`, `timestamp` and `decimal(precision, scale)`.
- `misfit` says what happens to a value that does not fit the type. With `fail`, the default, the load fails and no
  row is written. With `empty`, the value becomes null.
- A `double` or `decimal` value loaded as `int` or `bigint` loses its fraction, without an error. Use `double` or
  `decimal` to keep it.
- A load takes at most 2,000 columns, from a file of at most 5 GB.

The new table is a managed Apache Iceberg table. If the load fails, the table is removed. It stays when someone
else wrote to it or renamed it in the meantime, and when the platform cannot tell whether the rows arrived. The load then
ends with `KRISHIV_LOAD_OUTCOME_UNKNOWN`: look at the table before you load the file again.

### Add rows to a table

Use `"mode": "append"` with the same fields. The table must exist. All rows of the file arrive in one commit, so
readers see all of them or none.

### When a load ends

The operation's `progress` names the step: `copy`, `create_table`, `append` and, at the end, `done` with the number of
rows and the table. A load that fails names one of these classes, or the engine's own:

| Class | What it means | What to do |
|---|---|---|
| `KRISHIV_FILE_CHANGED` | The file has a newer version than the one you named | Preview the file again and load the new version |
| `KRISHIV_FILE_TOO_LARGE_TO_LOAD` | The file is larger than 5 GB | Split the file |
| `KRISHIV_LOAD_SOURCE_EXTERNAL` | The volume is external | Copy the file to a managed volume |
| `KRISHIV_LOAD_NO_SPACE` | The machine has no room for a copy of the file | Free some disk space, then load the file again with a new key |
| `KRISHIV_LOAD_FAILED` | The compute did not finish. No row was written | Load the file again with a new key |
| `KRISHIV_LOAD_INTERRUPTED` | The platform stopped during the load | Load the file again with a new key. If the name of the new table is taken, drop the empty table or use another name. When no table is there to drop, the name is free again after 24 hours |
| `KRISHIV_LOAD_OUTCOME_UNKNOWN` | The platform cannot tell whether the rows arrived | Look at the table's **History** before you load the file again. A table that the load created stays, perhaps empty |

A load cannot be cancelled. Writing may take up to 60 minutes and a preview up to 10; after that the load ends.

Each load is in the audit log as `table.load`, with the file, its version and the table. Refused loads are there too;
a load that the compute refuses is there as `compute.run`.

## Connections

> **Draft.** The console and the API list, create, change and drop connections, and [store their
> passwords](#store-a-password). Nothing connects to the database yet. The API takes a [test](#test-one), but the part of
> the data plane that runs it is not in this release, so a test ends with `KRISHIV_CONNECTION_NO_WORKER`. A database
> cannot be registered in the catalog with a connection yet.

A connection says how Krishiv signs in to one PostgreSQL database outside the platform: where the server is, which
database, which user, and which secret holds the password. It belongs to a workspace. A connection is for reading; it
never writes to the database.

**Catalog** lists the connections that you may use under **Connections**. Open one to see its host and database. People
who manage it also see the user, the read limits and which secrets it uses.

### What you need

- **`CREATE CONNECTION`** on the workspace. Workspace admins can grant it.
- **A secret with the password**, with `READ` on it and `USE` on its catalog and schema. A request names the secret,
  `catalog.schema.secret`, and never holds the password. [Store a password](#store-a-password) says how to create one.
- **A database user that can only read.** Krishiv does not need more.

### Options

| Option | Default | What it is |
|---|---|---|
| `host` | required | The server's name or IP address, without a scheme, user or port |
| `port` | 5432 | The server's port |
| `database` | required | One database, as PostgreSQL names it |
| `user` | required | The database user |
| `replication_user` | none | The database user that follows changes. It cannot be `user` |
| `tls` | `verify-full` | How the server's certificate is checked: `verify-full`, or `verify-ca`, which does not check the host name. `verify-ca` needs a certificate authority of your own, which a connection cannot have yet. A connection without TLS is not possible |
| `read.replica_host` | none | A replica to read from in place of `host` |
| `read.max_sessions` | 4 | The most sessions that the workspace opens at once, 1 to 64 |
| `read.statement_timeout_seconds` | 300 | After how many seconds the server ends a statement, at most 86,400 |
| `read.max_estimated_rows` | 10,000,000 | The most rows that a scan may be estimated to read |
| `read.parallel_min_rows` | 1,000,000 | From how many rows a table is read in parts at once |
| `read.parallel_on_primary` | `false` | Whether a table is read in parts from the primary too, and not only from a replica |
| `read.large_scan_hint` | `managers` | Who is told to import a table in place of reading it whole: `managers` or `everyone` |

`GET /api/v1/w/{ws}/connectors/postgres/manifest` answers the same options with their limits, for a program that builds
a form. `GET /api/v1/w/{ws}/connectors` lists the kinds of connection.

### Secrets

| Slot | Needed | What it is |
|---|---|---|
| `password` | yes | The password of `user` |
| `replication_password` | no | The password of `replication_user`. Only the work that needs it gets it: following changes, the setup check and the drop of a slot |

A change that leaves a slot out keeps its secret. `replication_password` sent as `null` is emptied.

### Store a password

A secret is an object of a schema, like a table. Its value is stored encrypted, and no call gives it back: a list, a
secret's own entry, the audit log and the events name the secret and never its value. You need `CREATE SECRET` and `USE`
on the schema, or to be a workspace admin. The schema cannot be one of a foreign catalog.

In the console, **Settings > Secrets** lists the secrets that you may see. There you add one, replace its value, change
its comment and drop it. The API does the same:

`POST /api/v1/w/{ws}/secrets` creates one:

```json
{
  "schema_id": "0197f0c2-7d3e-7c11-9a53-2f6b8f0e4c21",
  "name": "orders_password",
  "kind": "generic",
  "value": "…",
  "comment": "The reader of the orders database"
}
```

| Field | What it is |
|---|---|
| `schema_id` | The schema's id, as `GET /api/v1/w/{ws}/catalogs/{cat}/schemas` lists it |
| `kind` | `generic` for a password or a key, `git_credential` for a token of a Git server |
| `host` | Only for a `git_credential`, and required there: the server, such as `git.example.com` or `git.example.com:8443`, without `https://`, user or path. The credential goes to this host and no other |
| `value` | The value, at most 64 KiB |

- **List them** with `GET /api/v1/w/{ws}/secrets`, which takes `schema` and `kind` as filters. It shows the secrets that
  you may see, with the number of the current version and when it was last replaced.
- **Replace the value** with `POST /api/v1/w/{ws}/secrets/{id}:rotate` and `{"value": "…"}`. You need `MANAGE` on the
  secret, or to own it. The older values are deleted. A new `kind` or `host` is taken only here, together with a new
  value, so nobody can point a stored credential at another server.
- **Change the comment** with `PATCH /api/v1/w/{ws}/secrets/{id}`.
- **Drop it** with `DELETE /api/v1/w/{ws}/objects/{id}`. A dropped secret does not go to **Recently deleted**.

An answer `503` with the class `KRISHIV_SECRET_KEY_UNAVAILABLE` says that the install has no
[root key](../reference/install.md#the-root-key), or cannot read it. With the class
`KRISHIV_SECRET_KEY_REFUSED`, the key service that protects your organization's secrets refused to use the key: ask
whoever manages it to allow it again. Nothing was stored in either case.

### Create one

1. In **Catalog**, choose **New connection**, then **Postgres**.
2. Enter a name, the host, the database, the database user and the secret's name, `catalog.schema.secret`. The form
   never asks for the password itself. **More options** holds the certificate check and the read limits.
3. Choose **Create and continue**. A field that the server refuses is marked, and what you entered stays.

With the API, this is the body of `POST /api/v1/w/{ws}/connections`:

```json
{
  "name": "orders",
  "kind": "postgres",
  "secret_refs": { "password": "main.ops.orders_password" },
  "options": {
    "host": "db.example.com",
    "database": "orders",
    "user": "krishiv_reader",
    "read.max_sessions": 8
  }
}
```

### Who can do what

The person who creates a connection owns it. An owner, or someone with `MANAGE` on the connection, gives access to it
with the grants routes, `/api/v1/w/{ws}/grants`. The [access model](../reference/identity/access.md) explains verbs and
grants.

| To | You need |
|---|---|
| See the connection with its host, port and database, and use it | `USE` on the connection |
| Test it as it is saved | `USE` on the connection, and to be a member of the workspace or hold a role there |
| Test it with changes that are not saved | The rights that saving these changes needs |
| See and change every option, rename it, delete it | `MANAGE` on the connection |
| Change `host`, `port`, `tls` or `read.replica_host` | `MANAGE`, and `READ` on every secret that the request does not replace, because the passwords are then sent to the new place |
| Name another secret | `MANAGE`, and `READ` on the new secret |

If you do not see a connection that others use, ask its owner for `USE`.

### Test one

`POST /api/v1/w/{ws}/connections/{con}:test` asks the platform's data plane to sign in to the database and look at what
the user may read. No table is read. A test without a body uses the connection as it is saved. To try changes before you
save them, send them in the body, as `options` and `secret_refs`; nothing of the body is saved. The result is read in
the workspace, so an organization admin who is not in the workspace joins it first. The server in
`read.replica_host` is not tested, so a test that succeeds says nothing about it.

The answer is an operation. Ask for it until it has ended; its `progress` then lists each check with its result and,
for one that failed, what to do about it:

| Check | It passes when |
|---|---|
| `reach` | The server's name is found and the server answers on the port |
| `tls` | The connection is encrypted and the server's certificate is as `tls` asks |
| `login` | The server takes the user and the password |
| `database` | The database is there |
| `read_tables` | The user may read at least one table |
| `cdc_setup` | The server is set up for following changes. It only informs: a test succeeds without it |

A test waits about 10 seconds for the data plane, usually less than 15, and then runs for at most 30. One connection
runs one test at a time, and two more may wait. A workspace may begin 10 tests a minute; past that the API answers
`429`, and `Retry-After` says when to try again. A test that fails for another reason than a check has one of these
classes:

| Class | What it means | What to do |
|---|---|---|
| `KRISHIV_CONNECTION_NO_WORKER` | No data plane took the test in time | Nothing in this release runs tests yet |
| `KRISHIV_CONNECTION_BUSY` | Another test of the connection ran while this one waited | Test again when that one has ended |
| `KRISHIV_CONNECTION_CHANGED` | The connection was deleted, or its secret changed, before the test ran | Test again |
| `KRISHIV_CONNECTION_SECRET_UNAVAILABLE` | The secret could not be opened | Ask the platform's administrator |
| `KRISHIV_CONNECTION_TEST_LOST` | The test did not end in time | Test again |

The password goes to the data plane once for each test, and the audit log has a record of it
(`connection.secret_released`, with the name the asking process gave itself) beside
the one of the test (`connection.test`).

### Change or drop one

Open the connection. These need `MANAGE` on it:

- **Edit** changes the name and the options. If someone else changed the connection meanwhile, their changes are added
  to the form and yours are kept, and you save again.
- **Replace**, beside a secret, names another secret.
- **Drop connection** is in the menu beside the name.

With the API, `PATCH` changes only what you send. An option sent as `null` goes back to its default.

Dropping a connection is final: it does not go to **Recently deleted**, and its grants go with it. The secrets stay. A
connection that a catalog reads through cannot be dropped; the answer names the catalogs that you may see.

When a person leaves, their connections go to the person named to take over their objects.

### Live changes

> **Draft.** Nothing checks a slot or copies changes yet: a slot that you watch stays at **Not checked yet**.

A PostgreSQL connection has a **Live changes** tab. Copying the changes of a database as they happen needs a
*replication slot* on its server. PostgreSQL keeps its log until every slot has read it, so a slot that nobody reads can
fill the server's disk. A server that limits this with `max_slot_wal_keep_size` drops the slot's log instead, and the
slot is lost.

The tab lists the slots that Krishiv knows on this server and what is wrong with each:

| It says | When | What to do |
|---|---|---|
| Log left before the server drops what it needs | Less than half of the limit, or less than two hours at the present pace. Red below a quarter or 30 minutes | Start what reads the slot, or raise `max_slot_wal_keep_size` |
| No limit, so the disk can fill | More than 10 GiB held back on a server without a limit. Red above 40 GiB | Start what reads the slot, or drop the slot if nothing needs it |
| Lost | The log is gone | What reads the slot has to start again from a full copy |
| Last checked at a time | No answer from the server for three and a half minutes | See that Krishiv can reach the server |

**Watch a slot** adds one that another program uses. Krishiv only reads it and never drops it. **Stop watching**, in the
slot's menu, takes it off the list and leaves it on the server.

**Write the script** gives the SQL that an admin of the database runs once: a role that may read changes, its rights on
the tables you name, and a publication of them. Use a role of its own and not the connection's user, because a role that
reads changes may drop any slot of the server. The admin puts the password in where the script says so. Krishiv does not
run the script or keep it.

Everybody who may use the connection sees the slots. The rest needs `MANAGE` on it. With the API:
`GET /api/v1/w/{ws}/cdc/slots`, `POST …/connections/{con}/slots`, `DELETE …/connections/{con}/slots/{slot}` and
`POST …/connections/{con}:cdc-script`.

## Follow the changes of a database

> **Draft.** The API below is in place, but a pipeline cannot follow a database yet: the engine in this release does not
> read changes in a pipeline's run, and no worker signs in to the source for the platform. Until there is one, the
> setup check answers `503`, no slot is read, and a slot that should be dropped is shown as `orphaned`.

A pipeline can copy tables of a PostgreSQL database and then keep them up to date from the database's log. The source
keeps its log for the pipeline in a **replication slot**. The list of tables is a **publication**. Each table that a
pipeline follows is a **stream**.

One pipeline reads one source. A second pipeline that would follow the same connection is refused with
`KRISHIV_INGEST_SOURCE_ALREADY_READ`, and the answer names the first one. A pipeline can have up to 500 streams.

### Prepare the source

1. Ask for the SQL with `POST /api/v1/w/{ws}/connections/{con}:cdc-script`. An administrator of the source reads it and
   runs it. Krishiv never runs it.
2. Enter the new database user as `replication_user` of the connection, and name a secret as `replication_password`.
3. Check the source with `POST /api/v1/w/{ws}/connections/{con}:cdc-check`. This needs `MANAGE` on the connection.

```json
{
  "publication_name": "krishiv_orders",
  "tables": [{ "schema": "public", "table": "orders" }],
  "publication": "provided"
}
```

The answer is an operation. When it has succeeded, its `progress` says whether the source `passes`, and lists the
`findings`. A finding of severity `refuse` has to be put right first; each says how. `add_tables` is the SQL that adds
missing tables to the publication, or `null`.

With `"publication": "managed"` Krishiv makes the publication itself, under its own name. `publication_name` is still
required then, but the check does not look at a publication of that name.

A source whose `max_slot_wal_keep_size` is `-1` sets no limit on the log that it keeps, so a pipeline that stops can fill
its disk. The check refuses such a source unless you send `"allow_unbounded_wal": true`.

### Replication slots

Krishiv makes a slot only after a person confirmed it, in the [deploy of the pipeline](pipelines.md#confirm-replication-slots).
It drops the slot when the pipeline is deleted or no longer follows the source. A publication that Krishiv made is
dropped with it. One that you provided is never changed.

`GET /api/v1/w/{ws}/cdc/slots` lists the slots of the connections that you may use:

| State | Meaning |
|---|---|
| `creating` | The deploy is confirmed. The pipeline's next run makes the slot |
| `created` | The slot is there and nothing has read it yet |
| `active` | A run reads it |
| `idle` | No run reads it. The source keeps its log meanwhile |
| `lost` | The source has thrown away log that the slot needed. The streams have to be synced again |
| `dropping` | The drop is confirmed and is on its way |
| `orphaned` | The slot should be gone, and Krishiv could not drop it or cannot tell whose it is |

Each slot is read every 60 seconds. The list shows how much log the source keeps for it (`retained_wal_bytes`), how much
more fits (`safe_wal_size`) and, under `alerts`, what is wrong with it. A slot that you only
watch, because something else made it, is never dropped.

An `orphaned` slot says why in `orphan_cause`:

| Cause | Meaning | What to do |
|---|---|---|
| `unreachable` | The source did not answer | Nothing, if the source comes back: the drop is tried again, at most 6 hours apart |
| `in_use` | A reader still holds the slot | End that reader. The drop is tried again |
| `check_refused` | The server, database, plugin or owner is not the recorded one; `orphan_field` says which | Look at the source, then drop the slot by hand |
| `not_ours` | The name was taken before Krishiv made its slot | Look at the source and find out whose slot it is |

People with `MANAGE` on the connection can act on an orphaned slot. Both calls need its name as confirmation,
`{"slot_name": "krishiv_…"}`:

- `POST /api/v1/w/{ws}/cdc/slots/{slot}:drop` tries the drop again now. The answer is an operation. It is refused for
  `not_ours` and for a slot whose server was never recorded.
- `POST /api/v1/w/{ws}/cdc/slots/{slot}:mark-handled` removes it from the list. Use it once you dropped the slot
  yourself, or the source is gone for good. **It changes nothing on the source**: a slot that is still there keeps the
  log until the disk is full. While a drop is at work on the source the answer is `409`; try again when it has ended.

A connection keeps its host, port and database while a pipeline has a slot there: a change of them is refused with `409`.

### Streams

`GET /api/v1/w/{ws}/ingest/streams` lists the streams of the pipelines that you may read, newest first. Filter with
`pipeline_id` and `state`. Streams that were removed are listed only with `state=removed`. A page can hold fewer
streams than you asked for and still have a next page.

| State | Meaning |
|---|---|
| `pending` | It starts in the next run |
| `snapshotting` | The first copy is being made: `rows_copied` of about `rows_total` |
| `streaming` | It follows the changes. `lag_seconds` and `lag_bytes` say how far behind it is |
| `paused` | The pipeline is paused |
| `degraded` | It has trouble and is tried again |
| `failed` | It stopped. `last_error` says why; the other streams of the pipeline go on |
| `resync_pending`, `resyncing` | It is synced again from the start |
| `removed` | It is not followed any more. Its table stays |

`last_error` has the error class, the source's SQLSTATE, and the constraint and table. It never holds the source's message,
because that can quote a row. `GET .../ingest/streams/{stream}/events` is the history of a stream.

### Take one table out

`POST /api/v1/w/{ws}/ingest/streams/{stream}:detach` stops following one table, for instance one that holds the others
up. It needs `MANAGE` on the pipeline, the table's name and a reason:

```json
{ "source_object": "public.orders", "reason": "Its key changed." }
```

The pipeline's next run takes the table out of the publication that Krishiv made, and the other streams go on. The
target table and its rows stay. A deploy of the same files does not add the table again; take it out of the files too.

### Sync a table again

A stream whose table no longer matches the source can be copied again from the start. It takes two calls, and both need
`MANAGE` on the pipeline:

1. `POST .../ingest/streams/{stream}:resync` with `{"reason": "…"}` changes nothing. It answers with an estimate of the
   rows, bytes and time, and with warnings. `slots` says what the sync does to the replication slot on the source: a lost
   slot is dropped and made again. The list is empty when the slot stays. The request holds for one hour.
2. `POST /api/v1/w/{ws}/resync-requests/{resync}:confirm` with `{"table_name": "…"}`, the name of the target table,
   starts it in the pipeline's next run, and is the yes to what `slots` lists. If the slot was lost since you asked, the
   answer is `409` with the class `KRISHIV_CDC_CONFIRMATION_REQUIRED`, and nothing starts: ask again and confirm the new
   request. `GET /api/v1/w/{ws}/resync-requests/{resync}` says how far it is.

If the slot is lost between your yes and the run, the sync fails with `KRISHIV_CDC_SLOT_LOST`. Ask for it again.

A stream without a first copy (`changes`) cannot be synced again: `KRISHIV_INGEST_RESYNC_CANNOT_REPLAY`.

### Errors

| Class | What to do |
|---|---|
| `KRISHIV_CDC_CONFIRMATION_REQUIRED` | Look at `details.slots` and send the request again with the confirmation |
| `KRISHIV_CDC_NO_REPLICATION_ROLE` | Give the connection a `replication_user` and a `replication_password` |
| `KRISHIV_CDC_SLOT_ORPHANED` | Settle the orphaned slot first, as above |
| `KRISHIV_CDC_SLOT_LOST` | Sync the streams again |
| `KRISHIV_CDC_SLOT_IN_USE` | End the reader that holds the slot |
| `KRISHIV_INGEST_SOURCE_ALREADY_READ` | Add the table to the pipeline that the answer names |
| `KRISHIV_INGEST_STREAM_FAILED` | Look at the stream's `last_error` |

## Storage credentials and external locations

> **Draft.** The API lists, creates, changes and deletes both. Nothing assumes the role or reads the bucket yet, so a
> wrong role or folder is not noticed when you save it, and no catalog or table uses a location. The console has no page
> for them.

A **storage credential** names an AWS role that reaches files in your own account. It holds the role's ARN, never a key.
An **external location** is one `s3://` folder and the storage credential for it. Both belong to a workspace.

Create the credential first, with `POST /api/v1/w/{ws}/storage-credentials`:

```json
{
  "name": "sales-files",
  "cloud": "aws",
  "identity": { "role_arn": "arn:aws:iam::123456789012:role/krishiv-sales" }
}
```

Then the location, with `POST /api/v1/w/{ws}/external-locations` and the `id` from the first answer as
`credential_id`:

| Field | Default | What it is |
|---|---|---|
| `name` | required | Its name, unique in the workspace |
| `url` | required | The folder: `s3://bucket/folder` |
| `credential_id` | required | The storage credential for the folder |
| `read_only` | `false` | Whether nothing may be written there |

Two locations of a workspace cannot overlap: neither may be the same folder as the other, or inside it. A location in the
bucket of the platform's own managed files is refused too.

| To | You need |
|---|---|
| Create a storage credential | `CREATE STORAGE CREDENTIAL` on the workspace |
| Create an external location | `CREATE EXTERNAL LOCATION` on the storage credential |
| See either one | `USE` on it. The role of a credential is shown only with `MANAGE` |
| Rename or delete either one, or make a location read-only | `MANAGE` on it |
| Change a location's `url` or `credential_id`, or allow writes again | `MANAGE` on the location, and `CREATE EXTERNAL LOCATION` on the storage credential |

A storage credential that a location uses cannot be deleted. A location that a catalog uses cannot be deleted or moved to
another folder, also while the catalog is in **Recently deleted**.
