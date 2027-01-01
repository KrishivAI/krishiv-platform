// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The plan of a table load: read one file `platformd` copied, or a table of a catalog, cast its columns, and show the
//! first rows, append them to a table by name, or put them in place of the table's rows.
//!
//! **No SQL text.** Each field is a value in the plan, so a name or an option cannot become another statement: names
//! go out quoted, types come from [`ColumnType`], the bounds of a range are typed ([`Bound`]), and the path is the
//! caller's own ([`Source::File`]), never a person's text.
//!
//! **One commit a key.** A write carries the load's key as `krishiv.write.idempotencyKey`, a write option. The engine
//! writes it into the snapshot's summary ([`IDEMPOTENCY_KEY_SUMMARY`]) and commits nothing when a snapshot of the table
//! has it, so a repeat under the same key is safe while that snapshot is kept.

use std::collections::BTreeMap;

use crate::proto::{
    Aggregate, Alias, Cast, Command, DataSource, Expression, Filter, Limit, Literal,
    LiteralDecimal, NamedTable, Plan, Project, Read, Relation, UnresolvedAttribute,
    UnresolvedFunction, WriteOperationV2,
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

/// `Aggregate.GroupType`.
const GROUP_BY: i32 = 1;

/// The digits of Spark's widest decimal.
const WIDEST: i32 = 38;

/// What a load's session does. Each step has a session of its own, so a preview never runs in one that may write.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LoadStep {
    /// It shows the source's first rows ([`preview`]), or a column's highest value ([`highest`]).
    Preview,
    /// It writes the source's rows to a table ([`append`], [`replace`]).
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

/// What a load reads.
#[derive(Clone, PartialEq, Eq)]
pub enum Source {
    /// A file.
    File {
        /// Its path in the workspace's own folder, as `platformd` built it: never a person's text.
        path: String,
        /// How it is read.
        format: Format,
    },
    /// A table that the engine reads through its catalog.
    Table {
        /// The table.
        name: TableName,
        /// The rows to read; `None` for all.
        rows: Option<Between>,
    },
}

/// The rows whose `column` is above `from` and at most `to`. A row without a value there is in no range.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Between {
    /// The column.
    pub column: String,
    /// The value the rows are above; `None` from the lowest one.
    pub from: Option<Bound>,
    /// The highest value the rows have.
    pub to: Bound,
}

/// A value of the column that orders a table's rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Bound {
    /// A whole number.
    Number(i128),
    /// A moment, in microseconds since 1970 in UTC.
    Time(i64),
    /// A date and time of day without a zone, in microseconds since 1970 on the same clock.
    LocalTime(i64),
}

impl Bound {
    fn literal(self) -> Literal {
        match self {
            Self::Number(number) => match i64::try_from(number) {
                Ok(long) => Literal {
                    long: Some(long),
                    ..Literal::default()
                },
                Err(_) => Literal {
                    decimal: Some(LiteralDecimal {
                        value: number.to_string(),
                        precision: Some(WIDEST),
                        scale: Some(0),
                    }),
                    ..Literal::default()
                },
            },
            Self::Time(micros) => Literal {
                timestamp: Some(micros),
                ..Literal::default()
            },
            Self::LocalTime(micros) => Literal {
                timestamp_ntz: Some(micros),
                ..Literal::default()
            },
        }
    }
}

impl std::fmt::Debug for Source {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::File { format, .. } => f
                .debug_struct("File")
                .field("format", format)
                .finish_non_exhaustive(),
            Self::Table { name, rows } => f
                .debug_struct("Table")
                .field("name", name)
                .field("rows", rows)
                .finish(),
        }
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
    /// `timestamp_ntz`.
    TimestampNtz,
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
            Self::TimestampNtz => "timestamp_ntz".to_owned(),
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

/// One column of the load: read by its name in the source, cast, and written under the same name.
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

impl TableName {
    fn identifier(&self) -> String {
        [&self.catalog, &self.schema, &self.table]
            .map(|part| quoted(part))
            .join(".")
    }
}

fn attribute(name: &str) -> Expression {
    Expression {
        unresolved_attribute: Some(UnresolvedAttribute {
            unparsed_identifier: quoted(name),
        }),
        ..Expression::default()
    }
}

/// A function of the engine; `name` is this module's own word.
fn call(name: &'static str, arguments: Vec<Expression>) -> Expression {
    Expression {
        unresolved_function: Some(UnresolvedFunction {
            function_name: name.to_owned(),
            arguments,
        }),
        ..Expression::default()
    }
}

impl Between {
    fn condition(&self) -> Expression {
        let compare = |operator, bound: Bound| {
            let literal = Expression {
                literal: Some(bound.literal()),
                ..Expression::default()
            };
            call(operator, vec![attribute(&self.column), literal])
        };
        let to = compare("<=", self.to);
        match self.from {
            Some(from) => call("and", vec![compare(">", from), to]),
            None => to,
        }
    }
}

impl LoadColumn {
    fn expression(&self) -> Expression {
        let attribute = attribute(&self.name);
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

/// The source's rows, as they are read.
fn rows(source: &Source) -> Relation {
    match source {
        Source::File { path, format } => Relation {
            read: Some(Read {
                data_source: Some(DataSource {
                    format: Some(format.name().to_owned()),
                    options: format.options(),
                    paths: vec![path.clone()],
                }),
                ..Read::default()
            }),
            ..Relation::default()
        },
        Source::Table { name, rows: None } => all_of(name),
        Source::Table {
            name,
            rows: Some(between),
        } => Relation {
            filter: Some(Filter {
                input: Some(Box::new(all_of(name))),
                condition: Some(between.condition()),
            }),
            ..Relation::default()
        },
    }
}

fn all_of(table: &TableName) -> Relation {
    Relation {
        read: Some(Read {
            named_table: Some(NamedTable {
                unparsed_identifier: table.identifier(),
            }),
            ..Read::default()
        }),
        ..Relation::default()
    }
}

/// The plan that reads the highest value of `column` in `table`: one row with one value, empty when no row has one.
/// With `micros`, for a column of moments, the value is its microseconds since 1970, whatever the session's zone.
#[must_use]
pub fn highest(table: &TableName, column: &str, micros: bool) -> LoadPlan {
    let max = call("max", vec![attribute(column)]);
    LoadPlan {
        step: LoadStep::Preview,
        plan: Plan {
            root: Some(Relation {
                aggregate: Some(Aggregate {
                    input: Some(Box::new(all_of(table))),
                    group_type: GROUP_BY,
                    aggregate_expressions: vec![if micros {
                        call("unix_micros", vec![max])
                    } else {
                        max
                    }],
                }),
                ..Relation::default()
            }),
            command: None,
        },
    }
}

/// The plan of a preview: the source's first `limit` rows, not cast.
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

/// The plan that appends the source's `columns` to `table` by name, once under `key`. `None` without a column or with an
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

/// The plan that puts the source's `columns` in place of every row of `table`, in one commit and once under `key`. `None`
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
    let write = WriteOperationV2 {
        input: Some(input),
        table_name: table.identifier(),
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
        Source::File {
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

    fn decoded(load: LoadPlan) -> Result<Relation, prost::DecodeError> {
        let plan = Plan::decode(load.into_plan().encode_to_vec().as_slice())?;
        assert_eq!(plan.command, None);
        Ok(plan.root.unwrap_or_default())
    }

    /// `a > 1` as text, so that a test reads like the condition it checks.
    fn shown(e: &Expression) -> String {
        if let Some(name) = &e.unresolved_attribute {
            return name.unparsed_identifier.clone();
        }
        if let Some(call) = &e.unresolved_function {
            let arguments: Vec<_> = call.arguments.iter().map(shown).collect();
            return format!("{}({})", call.function_name, arguments.join(", "));
        }
        let literal = e.literal.clone().unwrap_or_default();
        literal
            .long
            .map(|n| n.to_string())
            .or(literal.timestamp.map(|n| format!("timestamp {n}")))
            .or(literal.timestamp_ntz.map(|n| format!("local {n}")))
            .or(literal.decimal.map(|d| format!("decimal {}", d.value)))
            .unwrap_or_default()
    }

    #[test]
    fn a_table_is_read_by_its_quoted_name_and_only_the_rows_of_the_range()
    -> Result<(), prost::DecodeError> {
        let name = table("shop", "public", "or`ders");
        let all = Source::Table {
            name: name.clone(),
            rows: None,
        };
        let read = |relation: Relation| {
            relation
                .read
                .and_then(|r| r.named_table)
                .unwrap_or_default()
                .unparsed_identifier
        };
        let limit = decoded(preview(&all, 1))?.limit.unwrap_or_default();
        assert_eq!(
            read(*limit.input.unwrap_or_default()),
            "`shop`.`public`.`or``ders`"
        );
        let wide = i128::from(i64::MAX) + 1;
        for (from, to, expected) in [
            (None, Bound::Number(9), "<=(`i``d`, 9)".to_owned()),
            (
                Some(Bound::Number(-3)),
                Bound::Number(wide),
                format!("and(>(`i``d`, -3), <=(`i``d`, decimal {wide}))"),
            ),
            (
                Some(Bound::Time(5)),
                Bound::Time(6),
                "and(>(`i``d`, timestamp 5), <=(`i``d`, timestamp 6))".to_owned(),
            ),
            (None, Bound::LocalTime(7), "<=(`i``d`, local 7)".to_owned()),
        ] {
            let some = Source::Table {
                name: name.clone(),
                rows: Some(Between {
                    column: "i`d".to_owned(),
                    from,
                    to,
                }),
            };
            let limit = decoded(preview(&some, 1))?.limit.unwrap_or_default();
            let filter = limit.input.unwrap_or_default().filter.unwrap_or_default();
            assert_eq!(shown(&filter.condition.unwrap_or_default()), expected);
            assert_eq!(
                read(*filter.input.unwrap_or_default()),
                "`shop`.`public`.`or``ders`"
            );
        }
        Ok(())
    }

    #[test]
    fn the_highest_value_is_one_row_of_the_whole_table() -> Result<(), prost::DecodeError> {
        for (micros, expected) in [(false, "max(`at`)"), (true, "unix_micros(max(`at`))")] {
            let load = highest(&table("shop", "public", "orders"), "at", micros);
            assert_eq!(load.step(), LoadStep::Preview);
            let aggregate = decoded(load)?.aggregate.unwrap_or_default();
            assert_eq!(aggregate.group_type, GROUP_BY);
            let values: Vec<_> = aggregate.aggregate_expressions.iter().map(shown).collect();
            assert_eq!(values, [expected]);
        }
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
