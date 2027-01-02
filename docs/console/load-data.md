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
> the data plane that runs it is not in this release, so a test ends with `KRISHIV_CONNECTION_NO_WORKER`. A database can
> be [registered](#register-a-database) in the catalog, but its schemas and tables are read by the same part, so opening
> it answers `KRISHIV_FOREIGN_NO_WORKER`.
> [Queries](#query-it-in-place) look a table up in the same lists, so they wait for that part too.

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
| `replication_password` | no | The password for change data capture, kept apart from the one for reads |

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
| Rotate its password | `MANAGE` on the connection and on the secret with the password, and to be a member of the workspace or hold a role there |
| Change `host`, `port`, `tls` or `read.replica_host` | `MANAGE`, and `READ` on every secret that the request does not replace, because the passwords are then sent to the new place |
| Name another secret | `MANAGE`, and `READ` on the new secret |
| Register a database with it | `CREATE FOREIGN CATALOG` on the connection, and `CREATE CATALOG` on the workspace |
| See who holds sessions on the database | `MANAGE` on the connection |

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

### Rotate the password

First change the user's password in the database. Then send the new one, with the connection's version in `If-Match`. Without it
the answer is `400`: the password goes to the host of the connection as you read it, and to no other.

```http
POST /api/v1/w/{ws}/connections/{con}:rotate
If-Match: "3"

{"value": "the new password"}
```

The platform tests the connection with the new password, as described under [Test one](#test-one), and saves it only when
the test passes. Until then, and when the test fails or does not run, the old password stays in use. The answer is an
operation; ask for it until it has ended.

- The password is a value of the connection's secret, so every connection with the same secret gets the new one. Only
  the connection that you name is tested. The answer lists the others that you manage in `shared_with`, at most 20. Other people's
  connections may have the secret too; the answer does not tell you.
- A secret has one rotation at a time. Another one meanwhile is answered with `409`. So is a repeat of the same request:
  the call takes no `Idempotency-Key`, so that nothing of the password is kept.
- If the connection is changed, or the secret gets another value, before the rotation ends, the new password is not
  saved and the operation ends with `KRISHIV_CONNECTION_CHANGED`. Start again.
- If the platform cannot store a value now, the answer is `503` with `KRISHIV_CONNECTION_SECRET_UNAVAILABLE`.
- A rotation counts as one of the workspace's 10 tests a minute.
- The password for replication is not rotated here. If the connection uses one secret for both, the answer is `409`;
  give each its own secret first.

The database refuses the old password from the moment you change it there. To avoid a gap, give the connection a second
database user with its own secret instead, and drop the first user later.

The audit log has `connection.rotate` for the beginning and the end. No record, log or answer has the password.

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

## Register a database

A registered database is a catalog of kind `foreign`. The catalog then shows the database's schemas, tables and
columns. Nothing is copied: the lists come from the database, with the connection's user, and
[a query](#query-it-in-place) reads the rows from the database when it runs.

1. Open the connection and choose **Register a database with it**.
2. Enter the name that the database gets in the catalog. To show only some schemas, enter their names with commas
   between them.
3. Choose **Register the database**.

With the API, this is the body of `POST /api/v1/w/{ws}/catalogs`:

```json
{
  "name": "crm",
  "kind": "foreign",
  "connection": "con_…",
  "options": {
    "database": "orders",
    "schemas": ["public", "sales"],
    "settings": { "read.statement_timeout_seconds": "60" }
  }
}
```

`schemas` left out shows all of them. `settings` holds `read.` options of the connection that this catalog makes
stricter; a value that is looser than the connection's is refused. `PATCH /api/v1/w/{ws}/catalogs/{cat}` changes the
comment, `schemas` and `settings`, and needs `MANAGE` on the catalog. To show a schema that the catalog does not show
yet, you also need `CREATE FOREIGN CATALOG` on the connection. The connection and the database cannot change.

### Browse it

Open the catalog to see its schemas, then a schema for its tables. A table shows its columns, its primary key and
about how many rows it has. The number is the database's own estimate, and it is empty for a table that the database
never analyzed.

With the API, a schema and a table are named in the path, percent-encoded, because they have no id. The
`id` in an answer is that name too:

- `GET /api/v1/w/{ws}/catalogs/{cat}/schemas`
- `GET /api/v1/w/{ws}/catalogs/{cat}/schemas/{schema}/tables`
- `GET /api/v1/w/{ws}/catalogs/{cat}/schemas/{schema}/tables/{table}`

The lists are kept in memory for five minutes. **Read the lists again**, or `POST /api/v1/w/{ws}/catalogs/{cat}:refresh`,
asks the database again, at most once in 10 seconds. A workspace may begin to read 20 databases a minute, and four
catalogs of one connection may wait at once; past that the API answers `429`, and `Retry-After` says when to try again.

A database with a very large number of tables is not listed whole. For someone who sees every table of the schema, the
answer then has `truncated` set to `true`.

### Who sees what

A list holds only what the connection's user may read in the database and what you have access to in Krishiv.

| To see | You need |
|---|---|
| The catalog | `USE` on it. The workspace role `viewer` does not give it |
| The names of its schemas | `USE` on the catalog |
| That a table exists | `USE` on the catalog, and a right on the table, such as `READ` |
| A table's columns | `READ` on the table |

A right on the catalog also counts for all that is in it. A grant on one schema or table goes by its exact name. If
the table is dropped in the database and another one gets its name, the grant holds for the new one. PostgreSQL's own
schemas are never shown.

What you may not see is answered as if it were not there, with `404`.

### Query it in place

Name a table with its catalog and schema, and join it with any other table:

```sql
SELECT o.id, c.region
FROM crm.public.orders AS o
JOIN main.sales.customers AS c ON c.id = o.customer_id
```

You need `USE` on the catalog and `READ` on the table. Queries only read: nothing is written to the database. Every
query reads the database again, with the connection's user, so it shows what the database has at that moment and adds
load there.

- **Names.** A name that differs from the database's only in upper and lower case is found too, if just one table or
  schema matches. If several do, the query fails and lists them.
- **Sessions.** A query takes a session of the database for each table that it reads at the same time. They count for
  the connection's `read.max_sessions`, together with its lists and tests. When all are in use, the query waits. Allow
  at least 2, or a join of two tables of the database may not finish.
- **Limits.** `read.statement_timeout_seconds` ends a read that takes too long, and `read.max_estimated_rows` refuses a
  table with more rows than that, by the database's estimate. The stricter value of the connection and the catalog
  counts.
- **Row filters and column masks.** If one in the catalog applies to you, you cannot read the catalog's tables in place.
- **Audit.** The audit log has an entry `connection.secret_released` each time a compute gets the password for a read.
  The password itself is never written there. A query on a table that you can see but not read is there as a refused
  `table.read`.

The platform's administrator allows it: it needs engine 0.4.0 or newer and
`KRISHIV_COMPUTES_LOCAL_ENGINE_FOREIGN_CATALOGS=true`. For a database at a private address,
`KRISHIV_COMPUTES_LOCAL_ENGINE_FOREIGN_NETWORKS` must name its network. See the
[settings](../reference/settings.md).

### When the lists cannot be read

| Class | What it means | What to do |
|---|---|---|
| `KRISHIV_FOREIGN_NO_WORKER` | No data plane answered in time | Try again in a minute, then ask the platform's administrator |
| `KRISHIV_FOREIGN_LISTING_FAILED` | The database, or the way to it, did not allow it | The message says which step failed, such as the password or the server's name. Correct the connection or the secret, then try again |

The database's own message is not shown, because it may hold data. The connection's page lists, under
**Who holds sessions**, what is signed in to the database now.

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
