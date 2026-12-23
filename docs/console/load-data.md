---
description: "Load a CSV, JSON or Parquet file from a volume into a table: preview it, create a table from it, or add its rows to a table that exists."
---

# Load data

A load reads one file of a volume and puts its rows in a table. It can preview the file, create a table from it, or add
its rows to a table that is there.

> **Draft.** Loads are in the API and not yet in the console. Nothing yet lets you create a volume either, so a load
> needs a volume that is already there.

## Before you load a file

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

## Preview the file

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

### File formats

| `format.type` | Options |
|---|---|
| `csv` | `header`: the first line holds the names (`true`). `separator`: one character (`,`). `encoding`: `utf8`, `latin1` or `utf16` (`utf8`). `multi_line`: a quoted value may hold a line break (`false`) |
| `json` | `multi_line`: `false` for one object on each line, `true` for one document (`false`) |
| `parquet` | none |

The value in brackets is used when you leave the option out.

## Create a table from the file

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

## Add rows to a table

Use `"mode": "append"` with the same fields. The table must exist. All rows of the file arrive in one commit, so
readers see all of them or none.

## When a load ends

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

Each load is in the audit log as `table.load`, with the file, its version and the table. Refused loads are there too; a load
that the compute refuses is there as `compute.run`.
