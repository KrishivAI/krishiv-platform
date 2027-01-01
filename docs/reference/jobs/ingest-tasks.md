---
description: "Load files of a volume, or tables of a registered database, into tables as a task of a job: the definition, what each run does, its errors, and what is not there yet."
---
# Ingest tasks

An `ingest` task loads files of a volume, or tables of a [registered database](../../console/load-data.md#register-a-database),
into tables. Each of its streams fills one table. The console makes a job that copies tables of a database, with
[**Copy tables**](../../console/load-data.md#copy-tables-on-a-schedule) on the page of a schema. Everything else goes
through the API: the console's job form has no ingest task yet.

## Load files

Each stream reads one file and replaces the rows of one table with the file's rows.

```json
{
  "key": "load",
  "kind": "ingest",
  "ingest": {
    "source": { "volume": "main.raw.drop" },
    "into": "main.raw",
    "streams": [
      { "table": "orders", "path": "orders/orders.csv", "format": "csv", "mode": "full" },
      { "table": "customers", "path": "customers.parquet", "format": "parquet", "mode": "full" }
    ]
  }
}
```

Files are loaded where the computes read the volumes' files, which is the `local` backend. On another install the task
fails and says so.

The fields of a stream that reads a file:

| Field | What it says |
|---|---|
| `table` | The name of the table in the schema `into`. It is made on the first run, with the columns of the file. |
| `path` | One file, from the volume's root. Folders and patterns are not read. |
| `format` | `csv`, `json` or `parquet`. |
| `mode` | `full`: the file's rows replace all rows of the table. |
| `header` | CSV: whether the first line holds the columns' names; `true` when left out. |
| `separator` | CSV: the character between two values; a comma when left out. |
| `encoding` | CSV: `utf8` (when left out), `latin1` or `utf16`. |
| `multi_line` | CSV and JSON: whether a value may go over lines; `false` when left out. |

## Copy tables of a database

`source` names the catalog of the registered database, and each stream one of its tables:

```json
{
  "key": "copy",
  "kind": "ingest",
  "ingest": {
    "source": { "catalog": "crm" },
    "into": "main.raw",
    "streams": [
      { "table": "public.customers", "mode": "full" },
      { "table": "public.orders", "mode": "append", "cursor": "id", "late_rows": "accepted" }
    ]
  }
}
```

| Field | What it says |
|---|---|
| `table` | The table in the database, as `schema.table`. The copy has the table's own name, in the schema `into`, which must exist. Two streams cannot fill the same table. A name with a dot in it cannot be given. |
| `mode` | `full`: the table's rows replace all rows of the copy. `append`: only rows above the highest `cursor` copied so far are added. |
| `cursor` | `append` only: a column whose values only grow. Its type is a whole number (`tinyint`, `smallint`, `int`, `bigint`, or a `decimal` without a fraction) or `timestamp` or `timestamp_ntz`. |
| `late_rows` | `append` only: `accepted`, which says that you know that a row may be missed. |

`append` has limits that come from the cursor:

- A row that is saved after a run, with a cursor at or below the highest one that the run copied, is never copied. This
  happens when a long transaction takes its number early and commits late.
- A row whose cursor is empty is never copied.
- Changed and deleted rows stay in the copy as they were. Use `full` when the copy must be exact.

A stream keeps its `mode` and `cursor`: what it copied before is known only by them. To change one, drop the copy, and the
next run makes it again.

A copy reads the database through a compute, like [a query in place](../../console/load-data.md#query-it-in-place), on
every backend that allows such queries. It needs engine 0.4.0 or newer, takes the same sessions, and obeys the same
limits. A table with more rows than `read.max_estimated_rows`, by the database's estimate, is refused.

## What a run does

- It runs as the identity the job runs as. That identity needs `READ` on the volume, or `USE` on the
  database's catalog and `READ` on the table there. It also needs the right to write the table, and for a table that is
  not there yet the right to create one. The compute must allow statements that write.
- The streams run one after another. One that fails does not stop the others; the task fails at the end and names the
  first stream that failed. A retry loads only the streams that have no end yet.
- A load is one commit, so a reader sees the old rows or the new ones. The commit carries the load's number. After a
  crash or a lost answer the next attempt looks in the table's history and does not load the same rows twice.
- When you cancel the run or it reaches its timeout, no further stream starts. The load that was already sent ends on the
  compute, with one commit or none.

## Errors

| Class | What to do |
|---|---|
| `KRISHIV_INGEST_TARGET_NOT_EMPTY` | The table has rows that no load of this stream wrote, or its history has expired. Empty the table, or name another one. |
| `KRISHIV_INGEST_SCHEMA_CHANGED` | The source has a column that the table does not have. Change the table or the source; a new column is not added to the table yet. |
| `KRISHIV_INGEST_TYPE_NOT_LOADED` | A column has a type that a load does not write, such as a list. The message names it. Leave the table out, or copy a view of the database without the column. |
| `KRISHIV_INGEST_SETTINGS_CHANGED` | The stream's mode or cursor is not the one that the table was loaded with. Set it back, drop the table so that the next run makes it again, or name another one. |
| `KRISHIV_FILE_CHANGED` | The file or the table kept changing during the load. Run the job again when the file is complete. |
| `KRISHIV_LOAD_OUTCOME_UNKNOWN` | The task stopped during the load. Run the job again: it looks whether the rows are in the table. |

## Not there yet

- Loads that name a connection. Register its database as a catalog, and name the catalog.
- `append` for files, and `overlap`, which reads the last rows again to find late ones.
- `merge`.
- `schema_changes` with `rescue`, and new columns with `add`: both `add` and `fail` fail the stream.
- An ingest task as the nested task of a **For each** task.
