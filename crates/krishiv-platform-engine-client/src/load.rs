// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The plan of a table load: read one file `platformd` copied, cast its columns, and show the first rows, append
//! them to a table by name, or put them in place of the table's rows.
//!
//! **No SQL text.** Each field is a value in the plan, so a name or an option cannot become another statement: names
//! go out quoted, types come from [`ColumnType`], and the path is the caller's own ([`Source::path`]), never a person's
//! text.
//!
//! **One commit a key.** A write carries the load's key as `krishiv.write.idempotencyKey`, a write option. The engine
//! writes it into the snapshot's summary ([`IDEMPOTENCY_KEY_SUMMARY`]) and commits nothing when a snapshot of the table
//! has it, so a repeat under the same key is safe while that snapshot is kept.

use std::collections::BTreeMap;

use crate::proto::{
    Alias, Cast, Command, DataSource, Expression, Limit, Plan, Project, Read, Relation,
    UnresolvedAttribute, WriteOperationV2,
};

/// The write option that makes a write commit once.
pub const IDEMPOTENCY_KEY_OPTION: &str = "krishiv.write.idempotencyKey";

/// Where the engine keeps the key: this property of the snapshot's summary.
pub const IDEMPOTENCY_KEY_SUMMARY: &str = "krishiv.idempotency-key";

/// `Expression.Cast.EvalMode`.
const EVAL_MODE_ANSI: i32 = 2;
const EVAL_MODE_TRY: i32 = 3;

/// `WriteOperationV2.Mode`.
const MODE_OVERWRITE: i32 = 2;
const MODE_APPEND: i32 = 4;

/// What a load's session does. Each step has a session of its own, so a preview never runs in one that may write.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LoadStep {
    /// It shows the file's first rows ([`preview`]).
    Preview,
    /// It writes the file's rows to a table ([`append`], [`replace`]).
    Append,
}

/// A plan only this module makes: the one thing a load's session takes.
#[derive(Clone, PartialEq)]
pub struct LoadPlan {
    step: LoadStep,
    plan: Plan,
}

impl LoadPlan {
    /// The step it belongs to.
    #[must_use]
    pub const fn step(&self) -> LoadStep {
        self.step
    }

    pub(crate) fn into_plan(self) -> Plan {
        self.plan
    }
}

impl std::fmt::Debug for LoadPlan {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LoadPlan")
            .field("step", &self.step)
            .finish_non_exhaustive()
    }
}

/// The encodings a text file is read in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Encoding {
    /// `UTF-8`.
    Utf8,
    /// `ISO-8859-1`.
    Latin1,
    /// `UTF-16`.
    Utf16,
}

impl Encoding {
    const fn name(self) -> &'static str {
        match self {
            Self::Utf8 => "UTF-8",
            Self::Latin1 => "ISO-8859-1",
            Self::Utf16 => "UTF-16",
        }
    }
}

/// How the file is read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Format {
    /// Comma separated values. Every column is read as text: the casts are the load's own.
    Csv {
        /// The first line names the columns.
        header: bool,
        /// What stands between two values.
        separator: char,
        /// The file's encoding.
        encoding: Encoding,
        /// A quoted value may hold line ends.
        multi_line: bool,
    },
    /// One JSON object a line, or one document (`multi_line`).
    Json {
        /// The file is one document.
        multi_line: bool,
    },
    /// Parquet, which says its own types.
    Parquet,
}

impl Format {
    const fn name(&self) -> &'static str {
        match self {
            Self::Csv { .. } => "csv",
            Self::Json { .. } => "json",
            Self::Parquet => "parquet",
        }
    }

    fn options(&self) -> BTreeMap<String, String> {
        let pairs = match self {
            Self::Csv {
                header,
                separator,
                encoding,
                multi_line,
            } => vec![
                ("header", header.to_string()),
                ("sep", separator.to_string()),
                ("encoding", encoding.name().to_owned()),
                ("multiLine", multi_line.to_string()),
                ("inferSchema", "false".to_owned()),
            ],
            Self::Json { multi_line } => vec![("multiLine", multi_line.to_string())],
            Self::Parquet => Vec::new(),
        };
        pairs.into_iter().map(|(k, v)| (k.to_owned(), v)).collect()
    }
}

/// The file a load reads.
#[derive(Clone, PartialEq, Eq)]
pub struct Source {
    /// Its path in the workspace's own folder, as `platformd` built it: never a person's text.
    pub path: String,
    /// How it is read.
    pub format: Format,
}

impl std::fmt::Debug for Source {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Source")
            .field("format", &self.format)
            .finish_non_exhaustive()
    }
}

/// The types a load casts to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColumnType {
    /// `string`.
    String,
    /// `bigint`.
    BigInt,
    /// `int`.
    Int,
    /// `double`.
    Double,
    /// `boolean`.
    Boolean,
    /// `date`.
    Date,
    /// `timestamp`.
    Timestamp,
    /// `decimal(p,s)`, made with [`ColumnType::decimal`].
    Decimal(DecimalType),
}

/// A decimal's digits, within what Spark allows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DecimalType {
    precision: u8,
    scale: u8,
}

impl ColumnType {
    /// `decimal(precision,scale)`; `None` outside 1 to 38 digits, or with more digits after the point than in all.
    #[must_use]
    pub const fn decimal(precision: u8, scale: u8) -> Option<Self> {
        if precision == 0 || precision > 38 || scale > precision {
            return None;
        }
        Some(Self::Decimal(DecimalType { precision, scale }))
    }

    /// The type in Spark's words.
    #[must_use]
    pub fn ddl(self) -> String {
        match self {
            Self::String => "string".to_owned(),
            Self::BigInt => "bigint".to_owned(),
            Self::Int => "int".to_owned(),
            Self::Double => "double".to_owned(),
            Self::Boolean => "boolean".to_owned(),
            Self::Date => "date".to_owned(),
            Self::Timestamp => "timestamp".to_owned(),
            Self::Decimal(DecimalType { precision, scale }) => {
                format!("decimal({precision},{scale})")
            }
        }
    }
}

/// What happens to a value that does not fit its column's type.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Misfit {
    /// The load fails.
    Fail,
    /// The value becomes empty (`NULL`).
    Empty,
}

/// One column of the load: read by its name in the file, cast, and written under the same name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadColumn {
    /// The name.
    pub name: String,
    /// The type it is cast to.
    pub column_type: ColumnType,
    /// What a value that does not fit does.
    pub misfit: Misfit,
}

/// A table by its three names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TableName {
    /// The catalog.
    pub catalog: String,
    /// The schema.
    pub schema: String,
    /// The table.
    pub table: String,
}

/// `name` as one quoted part of an identifier: whatever it holds, it stays one name.
fn quoted(name: &str) -> String {
    format!("`{}`", name.replace('`', "``"))
}

impl LoadColumn {
    fn expression(&self) -> Expression {
        let attribute = Expression {
            unresolved_attribute: Some(UnresolvedAttribute {
                unparsed_identifier: quoted(&self.name),
            }),
            ..Expression::default()
        };
        let cast = Expression {
            cast: Some(Cast {
                expr: Some(Box::new(attribute)),
                type_str: Some(self.column_type.ddl()),
                eval_mode: match self.misfit {
                    Misfit::Fail => EVAL_MODE_ANSI,
                    Misfit::Empty => EVAL_MODE_TRY,
                },
            }),
            ..Expression::default()
        };
        Expression {
            alias: Some(Alias {
                expr: Some(Box::new(cast)),
                name: vec![self.name.clone()],
            }),
            ..Expression::default()
        }
    }
}

/// The file's rows, as they are read.
fn rows(source: &Source) -> Relation {
    Relation {
        read: Some(Read {
            data_source: Some(DataSource {
                format: Some(source.format.name().to_owned()),
                options: source.format.options(),
                paths: vec![source.path.clone()],
            }),
        }),
        ..Relation::default()
    }
}

/// The plan of a preview: the file's first `limit` rows, not cast.
#[must_use]
pub fn preview(source: &Source, limit: u16) -> LoadPlan {
    LoadPlan {
        step: LoadStep::Preview,
        plan: Plan {
            root: Some(Relation {
                limit: Some(Limit {
                    input: Some(Box::new(rows(source))),
                    limit: i32::from(limit),
                }),
                ..Relation::default()
            }),
            command: None,
        },
    }
}

/// The plan that appends the file's `columns` to `table` by name, once under `key`. `None` without a column or with an
/// empty key, which the engine refuses.
#[must_use]
pub fn append(
    source: &Source,
    columns: &[LoadColumn],
    table: &TableName,
    key: &str,
) -> Option<LoadPlan> {
    write_plan(source, columns, table, key, MODE_APPEND)
}

/// The plan that puts the file's `columns` in place of every row of `table`, in one commit and once under `key`. `None`
/// as for [`append`].
#[must_use]
pub fn replace(
    source: &Source,
    columns: &[LoadColumn],
    table: &TableName,
    key: &str,
) -> Option<LoadPlan> {
    write_plan(source, columns, table, key, MODE_OVERWRITE)
}

fn write_plan(
    source: &Source,
    columns: &[LoadColumn],
    table: &TableName,
    key: &str,
    mode: i32,
) -> Option<LoadPlan> {
    if columns.is_empty() || key.is_empty() {
        return None;
    }
    let input = Relation {
        project: Some(Project {
            input: Some(Box::new(rows(source))),
            expressions: columns.iter().map(LoadColumn::expression).collect(),
        }),
        ..Relation::default()
    };
    let name = [&table.catalog, &table.schema, &table.table].map(|part| quoted(part));
    let write = WriteOperationV2 {
        input: Some(input),
        table_name: name.join("."),
        options: BTreeMap::from([(IDEMPOTENCY_KEY_OPTION.to_owned(), key.to_owned())]),
        mode,
    };
    Some(LoadPlan {
        step: LoadStep::Append,
        plan: Plan {
            root: None,
            command: Some(Command {
                write_operation_v2: Some(write),
                sql_command: None,
                pipeline_command: None,
            }),
        },
    })
}

#[cfg(test)]
mod tests {
    use prost::Message as _;

    use super::*;

    fn csv() -> Source {
        Source {
            path: "/data/o/1/w/2/.load/3/file".to_owned(),
            format: Format::Csv {
                header: true,
                separator: ';',
                encoding: Encoding::Latin1,
                multi_line: false,
            },
        }
    }

    fn table(catalog: &str, schema: &str, table: &str) -> TableName {
        TableName {
            catalog: catalog.to_owned(),
            schema: schema.to_owned(),
            table: table.to_owned(),
        }
    }

    fn write(load: LoadPlan) -> Option<WriteOperationV2> {
        assert_eq!(load.step(), LoadStep::Append);
        load.into_plan().command?.write_operation_v2
    }

    #[test]
    fn a_replace_is_the_same_write_in_overwrite_mode() {
        let columns = [LoadColumn {
            name: "id".to_owned(),
            column_type: ColumnType::BigInt,
            misfit: Misfit::Fail,
        }];
        let table = table("main", "shop", "orders");
        let added = append(&csv(), &columns, &table, "k").and_then(write);
        let replaced = replace(&csv(), &columns, &table, "k").and_then(write);
        assert_eq!(replaced.as_ref().map(|w| w.mode), Some(MODE_OVERWRITE));
        assert_eq!(
            replaced,
            added.map(|w| WriteOperationV2 {
                mode: MODE_OVERWRITE,
                ..w
            })
        );
        assert_eq!(replace(&csv(), &[], &table, "k"), None);
        assert_eq!(replace(&csv(), &columns, &table, ""), None);
    }

    #[test]
    fn a_preview_reads_the_first_rows_and_casts_nothing() -> Result<(), prost::DecodeError> {
        let load = preview(&csv(), 1000);
        assert_eq!(load.step(), LoadStep::Preview);
        let plan = Plan::decode(load.into_plan().encode_to_vec().as_slice())?;
        assert_eq!(plan.command, None);
        let limit = plan.root.and_then(|r| r.limit).unwrap_or_default();
        assert_eq!(limit.limit, 1000);
        let read = limit
            .input
            .and_then(|r| r.read)
            .and_then(|r| r.data_source)
            .unwrap_or_default();
        assert_eq!(read.format.as_deref(), Some("csv"));
        assert_eq!(read.paths, ["/data/o/1/w/2/.load/3/file"]);
        let option = |name: &str| read.options.get(name).map(String::as_str);
        assert_eq!(option("header"), Some("true"));
        assert_eq!(option("sep"), Some(";"));
        assert_eq!(option("encoding"), Some("ISO-8859-1"));
        assert_eq!(option("inferSchema"), Some("false"));
        Ok(())
    }

    #[test]
    fn an_append_casts_each_column_and_carries_its_key() {
        let columns = [
            LoadColumn {
                name: "id".to_owned(),
                column_type: ColumnType::BigInt,
                misfit: Misfit::Fail,
            },
            LoadColumn {
                name: "price".to_owned(),
                column_type: ColumnType::decimal(10, 2).unwrap_or(ColumnType::String),
                misfit: Misfit::Empty,
            },
        ];
        let write = append(&csv(), &columns, &table("lab", "n", "t"), "load-1")
            .and_then(write)
            .unwrap_or_default();
        assert_eq!(write.mode, 4);
        assert_eq!(write.table_name, "`lab`.`n`.`t`");
        assert_eq!(
            write
                .options
                .get(IDEMPOTENCY_KEY_OPTION)
                .map(String::as_str),
            Some("load-1")
        );
        let casts: Vec<_> = write
            .input
            .and_then(|r| r.project)
            .unwrap_or_default()
            .expressions
            .into_iter()
            .filter_map(|e| e.alias)
            .map(|a| {
                let cast = a.expr.and_then(|e| e.cast).unwrap_or_default();
                (a.name.join("."), cast.type_str, cast.eval_mode)
            })
            .collect();
        assert_eq!(
            casts,
            [
                ("id".to_owned(), Some("bigint".to_owned()), EVAL_MODE_ANSI),
                (
                    "price".to_owned(),
                    Some("decimal(10,2)".to_owned()),
                    EVAL_MODE_TRY
                ),
            ]
        );
    }

    /// A name that tries to be more than a name stays one quoted part, in the column and in the table.
    #[test]
    fn a_hostile_name_stays_one_name() {
        let hostile = "a`.`b`; DROP TABLE x --";
        let columns = [LoadColumn {
            name: hostile.to_owned(),
            column_type: ColumnType::String,
            misfit: Misfit::Fail,
        }];
        let write = append(&csv(), &columns, &table("lab", hostile, "t"), "k")
            .and_then(write)
            .unwrap_or_default();
        let part = "`a``.``b``; DROP TABLE x --`";
        assert_eq!(write.table_name, format!("`lab`.{part}.`t`"));
        let alias = write
            .input
            .and_then(|r| r.project)
            .and_then(|p| p.expressions.into_iter().next())
            .and_then(|e| e.alias)
            .unwrap_or_default();
        assert_eq!(alias.name, [hostile]);
        let name = alias
            .expr
            .and_then(|e| e.cast)
            .and_then(|c| c.expr)
            .and_then(|e| e.unresolved_attribute)
            .unwrap_or_default();
        assert_eq!(name.unparsed_identifier, part);
    }

    #[test]
    fn a_load_without_a_column_or_a_key_has_no_plan() {
        let column = LoadColumn {
            name: "a".to_owned(),
            column_type: ColumnType::Date,
            misfit: Misfit::Fail,
        };
        let to = table("lab", "n", "t");
        assert_eq!(append(&csv(), &[], &to, "k"), None);
        assert_eq!(append(&csv(), &[column], &to, ""), None);
    }

    #[test]
    fn a_decimal_has_the_digits_spark_allows() {
        assert_eq!(
            ColumnType::decimal(38, 38).map(ColumnType::ddl).as_deref(),
            Some("decimal(38,38)")
        );
        for (precision, scale) in [(0, 0), (39, 0), (5, 6)] {
            assert_eq!(ColumnType::decimal(precision, scale), None);
        }
    }

    #[test]
    fn a_source_and_a_plan_print_no_path() {
        assert!(!format!("{:?}", preview(&csv(), 1)).contains(".load"));
        assert!(!format!("{:?}", csv()).contains(".load"));
    }
}
