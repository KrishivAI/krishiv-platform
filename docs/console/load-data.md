---
description: "Load a CSV, JSON or Parquet file from a volume into a new table, or add its rows to a table you have: checking the column types, values that do not fit, and what to do when a load stops."
---

# Load data

## Table from a file

> **Draft.** The console's **Table from a file** page is written, but the `platformd` binary does not serve the load
> behind it yet, and nothing yet lets you create a volume to hold the file. Until then the console does not offer the
> page.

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
- **A compute that you may use.** It reads the file and writes the table.

The [access model](../reference/identity/access.md) explains verbs and grants.

### 1. The file

Type the volume's full name, for example `main.raw.landing`. Then do one of these:

- **Upload a file.** It goes to the volume's root and can be up to 5 GB. The console must be open at its `https`
  address.
- Type the **Path in the volume** of a file that is already there, for example `incoming/orders.csv`, and choose **Use
  this file**.

### 2. The columns

The console guesses from the file's name how to read it. Change what is wrong:

| Format | Options |
|---|---|
| CSV | **Separator**: comma, semicolon, tab or pipe. **Encoding**: UTF-8, ISO-8859-1 or UTF-16. Whether the first row holds the column names |
| JSON | One object on each line, or **One JSON document over many lines** |
| Parquet | None |

Choose **Read the first 1,000 rows**. This runs on the compute chosen at the top of the console. If that compute is
stopped, reading starts it, and it is billed while it runs. If you change an option afterwards, choose **Read again
with these options**.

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
| **Keep the column** as it is | Values that do not fit become empty (`NULL`), in the whole file |
| **Make the column text** | Every value is kept as it is written |
| **Stop; I will fix the file** | Nothing is loaded. Upload the corrected file and read it again |

The types are checked against the rows that were read, and the whole file only when it is loaded. If a value further
down does not fit a column for which you did not choose **Keep the column**, the load stops.

### 3. Where the rows go

Check the catalog, schema and table, which the console fills in from the volume and the file's name. Keep **Create a new
table**, read **What will be loaded**, and choose **Create the table**. When the load is done, the console opens the new
table.

The load takes the file as it was when you read it. If someone changes the file in between, nothing is loaded. Choose
**Read the file again** and check its columns.

### When a load does not finish

- **The load failed.** The console shows the reason. Correct it, and load the file again.
- **"It is not known whether the rows reached"** the table. The console lost the answer, and the load may have worked.
  Open the table and look at its **History** before you do anything else, because a second load could add the rows
  twice. If the rows are not there, choose **Start over**.

## Appends

> **Draft.** Adding a file's rows to a table is part of **Table from a file**, and waits for the same two things.

To add a file's rows to a table that exists, go through the same steps. In the third step, name the table, choose **Add
the rows to an existing table**, and then **Add the rows**. You need `WRITE` on the table, and not `CREATE TABLE` on
its schema.

- **Columns are matched by name**, not by their order in the file.
- **Rows are only added.** The rows in the table stay as they are. The page cannot replace a table's rows.
- **Loading the same file twice adds its rows twice.** The table's **History** shows each commit, so look there if you
  are not sure whether a file is in.
