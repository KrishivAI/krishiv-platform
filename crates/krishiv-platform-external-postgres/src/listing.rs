// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The schemas, tables and columns the role of a connection may read, from the database's catalogs. No statement here
//! reads a row of the customer's tables, the text of a default or of a check clause, or a statistic that holds values.
//!
//! A listing is cut at [`TABLES_PER_SCHEMA`] tables in a schema and at [`MAX_BYTES`] of text in all, and says so on
//! each schema it cut.

use std::pin::pin;
use std::time::Duration;

use futures_util::StreamExt as _;
use tokio_postgres::{Client, SimpleQueryMessage};

use crate::pg_check::{begin, broken, run};
use crate::reason::Reason;

/// Most tables read from one schema.
pub const TABLES_PER_SCHEMA: usize = 10_000;
/// Most bytes one listing may hold, names, comments and a fixed charge for each row: what `platformd` keeps of one
/// catalog.
pub const MAX_BYTES: usize = 16 * 1024 * 1024;
/// What a row costs besides its text, so that rows of empty values fill a listing too.
const ROW_BYTES: usize = 64;
/// Rows of one `FETCH`, so that a long listing is left as soon as it is full.
const BATCH: usize = 1_000;

/// The schemas the role may use, and whether each has more tables than a listing reads. The number is
/// [`TABLES_PER_SCHEMA`].
const SCHEMAS: &str = "SELECT n.nspname, left(obj_description(n.oid, 'pg_namespace'), 4096), \
      (SELECT count(*) FROM pg_class c WHERE c.relnamespace = n.oid \
        AND c.relkind IN ('r', 'p', 'v', 'm', 'f') AND has_any_column_privilege(c.oid, 'SELECT')) > 10000 \
    FROM pg_namespace n \
    WHERE n.nspname !~ '^pg_' AND n.nspname <> 'information_schema' AND has_schema_privilege(n.oid, 'USAGE') \
    ORDER BY n.nspname";

/// One row per readable column, and one for a table without any. The table's comment comes with its first row only.
const COLUMNS: &str = "WITH t AS ( \
      SELECT c.oid, n.nspname, c.relname, c.relkind, c.reltuples, \
        row_number() OVER (PARTITION BY c.relnamespace ORDER BY c.relname) AS place \
      FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
      WHERE n.nspname !~ '^pg_' AND n.nspname <> 'information_schema' AND has_schema_privilege(n.oid, 'USAGE') \
        AND c.relkind IN ('r', 'p', 'v', 'm', 'f') AND has_any_column_privilege(c.oid, 'SELECT')) \
    SELECT t.nspname, t.relname, t.relkind, \
      CASE WHEN row_number() OVER (PARTITION BY t.oid ORDER BY a.attnum) = 1 \
        THEN left(obj_description(t.oid, 'pg_class'), 4096) END, \
      t.reltuples::int8, a.attname, format_type(a.atttypid, a.atttypmod), a.attnotnull, \
      left(col_description(t.oid, a.attnum), 4096), k.place, \
      (SELECT i.indnkeyatts FROM pg_index i WHERE i.indrelid = t.oid AND i.indisprimary) \
    FROM t \
    LEFT JOIN pg_attribute a ON a.attrelid = t.oid AND a.attnum > 0 AND NOT a.attisdropped \
      AND has_column_privilege(t.oid, a.attnum, 'SELECT') \
    LEFT JOIN LATERAL ( \
      SELECT u.place FROM pg_index i, unnest(i.indkey::int2[]) WITH ORDINALITY AS u(attnum, place) \
      WHERE i.indrelid = t.oid AND i.indisprimary AND u.attnum = a.attnum AND u.place <= i.indnkeyatts) k ON true \
    WHERE t.place <= 10000 \
    ORDER BY t.nspname, t.relname, a.attnum";

/// What a relation is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TableKind {
    /// An ordinary table.
    Table,
    /// A table split into partitions.
    Partitioned,
    /// A view.
    View,
    /// A materialized view.
    MaterializedView,
    /// A foreign table of the customer's database.
    Foreign,
}

/// One column the role may read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Column {
    /// As the database has it, case kept.
    pub name: String,
    /// As `format_type` writes it.
    pub data_type: String,
    /// Whether it may hold null.
    pub nullable: bool,
    /// The owner's comment.
    pub comment: Option<String>,
}

/// One table or view.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Table {
    /// As the database has it, case kept.
    pub name: String,
    /// What it is.
    pub kind: TableKind,
    /// The owner's comment.
    pub comment: Option<String>,
    /// The planner's estimate; `None` when the table was never analyzed.
    pub estimated_rows: Option<u64>,
    /// The key's column names in the key's order. Empty without a key, and when the role may not read all of it.
    pub primary_key: Vec<String>,
    /// The readable columns, in the table's order.
    pub columns: Vec<Column>,
}

/// One schema the role may use.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Schema {
    /// As the database has it, case kept.
    pub name: String,
    /// The owner's comment.
    pub comment: Option<String>,
    /// Whether tables of this schema were left out.
    pub truncated: bool,
    /// By name.
    pub tables: Vec<Table>,
}

/// Puts the rows of the two statements together and counts their bytes.
struct Assembler {
    schemas: Vec<Schema>,
    /// The key of the last table: each column's place in it, and how many columns it has.
    key: (Vec<(usize, String)>, usize),
    /// Where the last table is.
    last: Option<usize>,
    bytes: usize,
    max_bytes: usize,
}

impl Assembler {
    const fn new(max_bytes: usize) -> Self {
        Self {
            schemas: Vec::new(),
            key: (Vec::new(), 0),
            last: None,
            bytes: 0,
            max_bytes,
        }
    }

    /// Takes the bytes of one row. False when the listing is full.
    fn take(&mut self, row: &[Option<&str>]) -> bool {
        let bytes: usize = row.iter().flatten().map(|value| value.len()).sum();
        self.bytes = self.bytes.saturating_add(bytes).saturating_add(ROW_BYTES);
        self.bytes <= self.max_bytes
    }

    fn schema(&mut self, row: &[Option<&str>]) -> Result<bool, Reason> {
        if !self.take(row) {
            return Ok(false);
        }
        self.schemas.push(Schema {
            name: required(row, 0)?,
            comment: optional(row, 1),
            truncated: required(row, 2)? == "t",
            tables: Vec::new(),
        });
        Ok(true)
    }

    /// One row of [`COLUMNS`]. False when the listing is full: the table it was on is left out.
    fn column(&mut self, row: &[Option<&str>]) -> Result<bool, Reason> {
        let schema = required(row, 0)?;
        let name = required(row, 1)?;
        let at = self.schemas.iter().position(|s| s.name == schema);
        let same = at.is_some_and(|at| {
            let last = self.schemas[at].tables.last();
            self.last == Some(at) && last.is_some_and(|table| table.name == name)
        });
        // Every row read counts, listed or not.
        if !self.take(row) {
            if let Some(at) = at.filter(|_| same) {
                self.schemas[at].tables.pop();
                self.last = None;
            }
            self.finish_key();
            // Rows come by schema and table, so this schema and every later one lost tables.
            for later in self.schemas.iter_mut().filter(|s| s.name >= schema) {
                later.truncated = true;
            }
            return Ok(false);
        }
        // A schema created between the two statements is not listed.
        let Some(at) = at else {
            return Ok(true);
        };
        if !same {
            self.finish_key();
            let table = Table {
                name,
                kind: kind(&required(row, 2)?)?,
                comment: optional(row, 3),
                estimated_rows: optional(row, 4).and_then(|rows| rows.parse().ok()),
                primary_key: Vec::new(),
                columns: Vec::new(),
            };
            self.schemas[at].tables.push(table);
            self.last = Some(at);
            self.key.1 = optional(row, 10)
                .and_then(|width| width.parse().ok())
                .unwrap_or(0);
        }
        let Some(column) = optional(row, 5) else {
            return Ok(true);
        };
        if let Some(place) = optional(row, 9).and_then(|place| place.parse().ok()) {
            self.key.0.push((place, column.clone()));
        }
        let column = Column {
            name: column,
            data_type: required(row, 6)?,
            nullable: required(row, 7)? == "f",
            comment: optional(row, 8),
        };
        if let Some(table) = self.schemas[at].tables.last_mut() {
            table.columns.push(column);
        }
        Ok(true)
    }

    /// Gives the last table its key, if every column of it was read.
    fn finish_key(&mut self) {
        let (mut key, width) = std::mem::take(&mut self.key);
        let Some(at) = self.last else {
            return;
        };
        if key.len() == width
            && let Some(table) = self.schemas[at].tables.last_mut()
        {
            key.sort_unstable();
            table.primary_key = key.into_iter().map(|(_, name)| name).collect();
        }
    }

    fn finish(mut self) -> Vec<Schema> {
        self.finish_key();
        self.schemas
    }
}

fn required(row: &[Option<&str>], column: usize) -> Result<String, Reason> {
    optional(row, column).ok_or_else(broken)
}

fn optional(row: &[Option<&str>], column: usize) -> Option<String> {
    row.get(column).copied().flatten().map(str::to_owned)
}

fn kind(relkind: &str) -> Result<TableKind, Reason> {
    match relkind {
        "r" => Ok(TableKind::Table),
        "p" => Ok(TableKind::Partitioned),
        "v" => Ok(TableKind::View),
        "m" => Ok(TableKind::MaterializedView),
        "f" => Ok(TableKind::Foreign),
        _ => Err(broken()),
    }
}

/// Lists what the role of `client` may read, in one read-only transaction. The caller has spawned the
/// [`crate::Driver`] and bounds the whole call; each statement may take `statement_timeout`.
///
/// # Errors
/// The [`Reason`] of the statement that failed.
pub async fn list(client: &Client, statement_timeout: Duration) -> Result<Vec<Schema>, Reason> {
    run(client, &begin(statement_timeout)).await?;
    let mut assembler = Assembler::new(MAX_BYTES);
    if read(client, SCHEMAS, |row| assembler.schema(row)).await? {
        read(client, COLUMNS, |row| assembler.column(row)).await?;
    } else {
        // Not even the schemas fit: the last one kept says that more is missing.
        if let Some(last) = assembler.schemas.last_mut() {
            last.truncated = true;
        }
    }
    run(client, "COMMIT").await?;
    Ok(assembler.finish())
}

/// Gives each row of `sql` to `take` through a cursor, until it answers false. Returns whether all rows were taken.
async fn read(
    client: &Client,
    sql: &str,
    mut take: impl FnMut(&[Option<&str>]) -> Result<bool, Reason>,
) -> Result<bool, Reason> {
    run(
        client,
        &format!("DECLARE listing NO SCROLL CURSOR FOR {sql}"),
    )
    .await?;
    let fetch = format!("FETCH FORWARD {BATCH} FROM listing");
    let all = loop {
        // Row by row: a server decides how much it answers, and nothing of it may pile up here before it is counted.
        let mut messages = pin!(
            client
                .simple_query_raw(&fetch)
                .await
                .map_err(|e| Reason::of_query(&e))?
        );
        let mut rows = 0;
        let mut full = false;
        while let Some(message) = messages.next().await {
            let SimpleQueryMessage::Row(row) = message.map_err(|e| Reason::of_query(&e))? else {
                continue;
            };
            rows += 1;
            if rows > BATCH {
                return Err(broken());
            }
            let values = (0..row.len())
                .map(|column| row.try_get(column).map_err(|_| broken()))
                .collect::<Result<Vec<_>, _>>()?;
            if !take(&values)? {
                full = true;
                break;
            }
        }
        if full || rows < BATCH {
            break !full;
        }
    };
    run(client, "CLOSE listing").await?;
    Ok(all)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_statement_names_a_place_that_holds_values() {
        for sql in [SCHEMAS, COLUMNS] {
            let sql = sql.to_ascii_lowercase();
            for name in [
                "pg_stats",
                "pg_statistic",
                "pg_attrdef",
                "column_default",
                "check_clause",
                "consrc",
                "conbin",
                "pg_get_expr",
                "pg_get_viewdef",
            ] {
                assert!(!sql.contains(name), "{name}: {sql}");
            }
        }
        assert!(SCHEMAS.contains(&format!("> {TABLES_PER_SCHEMA} ")));
        assert!(COLUMNS.contains(&format!("t.place <= {TABLES_PER_SCHEMA} ")));
    }

    fn column<'a>(
        schema: &'a str,
        table: &'a str,
        name: &'a str,
        place: Option<&'a str>,
        width: Option<&'a str>,
    ) -> [Option<&'a str>; 11] {
        [
            Some(schema),
            Some(table),
            Some("r"),
            None,
            Some("-1"),
            Some(name),
            Some("integer"),
            Some("t"),
            None,
            place,
            width,
        ]
    }

    fn with_schemas(max_bytes: usize, names: &[&str]) -> Assembler {
        let mut assembler = Assembler::new(max_bytes);
        for name in names {
            assert_eq!(
                assembler.schema(&[Some(name), None, Some("f")]),
                Ok(true),
                "{name}"
            );
        }
        assembler
    }

    #[test]
    fn names_are_kept_as_they_are_and_the_key_has_its_order() {
        let mut assembler = with_schemas(MAX_BYTES, &["A/b %\"."]);
        for row in [
            column("A/b %\".", "Ünï", "b", Some("2"), Some("2")),
            column("A/b %\".", "Ünï", "a", Some("1"), Some("2")),
            // Only one of the two key columns is readable.
            column("A/b %\".", "z", "a", Some("1"), Some("2")),
        ] {
            assert_eq!(assembler.column(&row), Ok(true));
        }
        let schemas = assembler.finish();
        assert_eq!(schemas[0].name, "A/b %\".");
        let tables = &schemas[0].tables;
        assert_eq!(tables[0].name, "Ünï");
        assert_eq!(tables[0].primary_key, ["a", "b"]);
        assert_eq!(tables[0].estimated_rows, None);
        assert!(!tables[0].columns[0].nullable);
        assert!(tables[1].primary_key.is_empty());
    }

    #[test]
    fn rows_of_a_schema_that_is_not_listed_fill_the_listing() {
        let row = column("between", "t", "x", None, None);
        let bytes = ROW_BYTES + row.iter().flatten().map(|v| v.len()).sum::<usize>();
        let mut assembler = with_schemas(ROW_BYTES + 2 + 2 * bytes, &["a"]);
        let taken = [(); 3].map(|()| assembler.column(&row));
        assert_eq!(taken, [Ok(true), Ok(true), Ok(false)]);
        let schemas = assembler.finish();
        assert_eq!((schemas.len(), schemas[0].tables.len()), (1, 0));
    }

    #[test]
    fn a_full_listing_drops_the_table_it_was_on_and_marks_what_lost_tables() {
        let rows = [
            column("b", "one", "x", None, None),
            column("b", "two", "x", None, None),
            column("b", "two", "y", None, None),
        ];
        let bytes =
            |row: &[Option<&str>]| ROW_BYTES + row.iter().flatten().map(|v| v.len()).sum::<usize>();
        // Room for the schemas and two rows.
        let room = 3 * (ROW_BYTES + 2) + bytes(&rows[0]) + bytes(&rows[1]);
        let mut assembler = with_schemas(room, &["a", "b", "c"]);
        assert_eq!(assembler.column(&rows[0]), Ok(true));
        assert_eq!(assembler.column(&rows[1]), Ok(true));
        assert_eq!(assembler.column(&rows[2]), Ok(false));
        let schemas = assembler.finish();
        let cut: Vec<bool> = schemas.iter().map(|s| s.truncated).collect();
        assert_eq!(cut, [false, true, true]);
        assert_eq!(schemas[1].tables.len(), 1);
        assert_eq!(schemas[1].tables[0].name, "one");
    }

    #[test]
    fn rows_of_empty_values_fill_a_listing() {
        let mut assembler = Assembler::new(2 * ROW_BYTES);
        let row = [Some(""), None, Some("")];
        assert_eq!(assembler.schema(&row), Ok(true));
        assert_eq!(assembler.schema(&row), Ok(true));
        assert_eq!(assembler.schema(&row), Ok(false));
    }
}
