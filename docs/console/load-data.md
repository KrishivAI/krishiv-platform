---
description: "Load a CSV, JSON or Parquet file from a volume into a new table, or add its rows to a table you have: checking the column types, values that do not fit, and what to do when a load stops."
---

# Load data

## Table from a file

> **Draft.** Nothing yet lets you create a volume to hold the file, so a load needs a volume that is already there.

**Table from a file** takes one CSV, JSON or Parquet file from a volume and makes a table of it, in three steps: the
file, its columns, and where the rows go. To add the rows to a table that exists, see [Appends](#appends).

There are two ways to start:

- Choose **+ New**, then **Table from a file**.
- In a volume, choose **Load into a table** next to a file. Files whose names end in `.csv`, `.tsv`, `.tab`, `.json`,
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

### 1. The file

Type the volume's full name, for example `main.raw.landing`. Then do one of these:

- **Upload a file.** It goes to the volume's root under its own name, and can be up to 5 GB. If the root already has a
  file of that name, the upload is refused: rename your file, or use the one that is there. The console must be open at
  its `https` address.
- Under **Or a file already in the volume**, type the path of a file, for example `incoming/orders.csv`, and choose
  **Use this file**.

The console then reads the file's first 1,000 rows at once, on the compute chosen at the top of the console. So choose
the compute first. If it is stopped, the read starts it, and it is billed while it runs.

**Load into a table** in a volume opens the second step with that file. Nothing is read until you choose **Read the
first 1,000 rows**.

### 2. The columns

The console guesses from the file's name how to read it. Change what is wrong, then choose **Read again with these
options**:

| Format | Options |
|---|---|
| CSV | **Separator**: comma, semicolon, tab or pipe. **Encoding**: UTF-8, ISO-8859-1 or UTF-16. Whether the first row holds the column names |
| JSON | One object on each line, or **One JSON document over many lines** |
| Parquet | None |

If the read fails, the console shows why. Correct the cause and read the file again.

The console shows up to 50 of the rows, with a type above each column that you can change. No table is written in this
step.

For a column of text, the console proposes another type when at least 95% of the values that are not empty fit it. Some
columns that look like numbers stay text, because a number would lose part of what is written: codes with leading
zeros, values with a leading `+`, and numbers with more digits than a `double` keeps.

Also check these:

- **Decimals are rounded.** A number with more decimal places than its column's type keeps is rounded, also in rows
  past the first 1,000.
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

### 3. Where the rows go

Check the catalog, schema and table, which the console fills in from the volume and the file's name. Keep **Create a new
table**, read **What will be loaded**, and choose **Create the table**. When the load is done, the console opens the new
table.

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

To add a file's rows to a table that exists, go through the same steps. In the third step, name the table, choose **Add
the rows to an existing table**, and then **Add the rows**. You need `WRITE` on the table.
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

The new table is a managed Apache Iceberg table. If the load fails, the table is removed, unless someone else wrote to
it in the meantime.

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
