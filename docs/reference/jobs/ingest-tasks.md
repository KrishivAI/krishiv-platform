---
description: "Load files of a volume into tables as a task of a job: the definition, what each run does, its errors, and what is not there yet."
---
# Ingest tasks

An `ingest` task loads files of a volume into tables. Each of its streams reads one file and replaces the rows of one
table with the file's rows. Create it through the API: the console's job form has no ingest task yet.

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

It runs where the computes read the volumes' files, which is the `local` backend. On another install the task fails and
says so.

## The fields of a stream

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

## What a run does

- It runs as the identity the job runs as. That identity needs `READ` on the volume, the right to write the table, and
  for a table that is not there yet the right to create one. The compute must allow statements that write.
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
| `KRISHIV_INGEST_SCHEMA_CHANGED` | The file's columns are not the table's. Change the table or the file; a new column is not added to the table yet. |
| `KRISHIV_FILE_CHANGED` | The file or the table kept changing during the load. Run the job again when the file is complete. |
| `KRISHIV_LOAD_OUTCOME_UNKNOWN` | The task stopped while the file was loaded. Run the job again: it looks whether the rows are in the table. |

## Not there yet

- Loads from a connection.
- `append` and `merge`.
- `schema_changes` with `rescue`, and new columns with `add`: both `add` and `fail` fail the stream.
- An ingest task as the nested task of a **For each** task.
