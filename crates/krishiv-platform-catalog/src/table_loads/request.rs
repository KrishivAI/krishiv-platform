// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The body of `POST /table-loads`, and the load it asks for once every field is checked.
//!
//! No field is SQL, a path on a machine or an engine option: a type is one of a fixed list, a format one of three with
//! its own typed options, and a name goes to the engine as a part of a plan.

use std::collections::HashSet;

use krishiv_platform_types::{ApiError, FieldProblem, PlatformId, VolumeId};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::names::{Name, NameLevel, name_key};
use crate::volumes::FilePath;
use crate::volumes::route::{path_refusal, refused};
use crate::volumes::versions::VersionName;

/// Most columns a load reads.
pub const MAX_COLUMNS: usize = 2_000;

/// Longest column name, in characters.
pub const MAX_COLUMN_NAME: usize = 255;

/// Most digits of a decimal.
const MAX_PRECISION: u8 = 38;

const REFUSED: &str = "The table load cannot be read.";

const TYPES: &str = "is not a type a load can give a column: use string, bigint, int, double, boolean, date, timestamp, \
                     timestamp_ntz or decimal(precision, scale)";

/// What to load, and where to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct TableLoadRequest {
    /// The compute that reads the file, by name. The caller needs `RUN` on it.
    pub compute: String,
    /// The file.
    pub source: LoadSourceFile,
    /// How to read the file.
    pub format: LoadFormat,
    /// What to do with its rows.
    pub mode: LoadMode,
    /// The table; required by `create` and `append`, refused for `preview`.
    #[serde(default)]
    pub target: Option<LoadTarget>,
    /// The columns to load, matched to the file and to the table by name; required by `create` and `append`, refused
    /// for `preview`.
    #[serde(default)]
    pub columns: Option<Vec<LoadColumn>>,
}

/// One version of one file of a volume.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct LoadSourceFile {
    /// The volume's id (`vol_...`).
    pub volume: String,
    /// The file's path in the volume.
    pub path: String,
    /// The version to load, as the volume's version list names it. A load of a file that has a newer version is
    /// refused with `KRISHIV_FILE_CHANGED`.
    pub version: String,
}

/// How a file is read. A variant has braces so that an unknown option is refused.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum LoadFormat {
    /// Text with a separator.
    Csv {
        /// Whether the first line holds the columns' names.
        #[serde(default = "yes")]
        header: bool,
        /// The one character between two values.
        #[serde(default = "comma")]
        separator: String,
        /// The text's encoding.
        #[serde(default)]
        encoding: LoadEncoding,
        /// Whether a quoted value may hold a line break.
        #[serde(default)]
        multi_line: bool,
    },
    /// JSON: one object a line, or one document.
    Json {
        /// Whether the file is one document and not one object a line.
        #[serde(default)]
        multi_line: bool,
    },
    /// Parquet.
    Parquet {},
}

fn yes() -> bool {
    true
}

fn comma() -> String {
    ",".to_owned()
}

/// A CSV file's encoding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum LoadEncoding {
    /// UTF-8.
    #[default]
    Utf8,
    /// ISO 8859-1.
    Latin1,
    /// UTF-16.
    Utf16,
}

/// What a load does with the rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum LoadMode {
    /// Read the first 1,000 rows and write nothing.
    Preview,
    /// Make the table, then append the rows to it. A load that fails leaves no table.
    Create,
    /// Append the rows to a table that is there.
    Append,
}

impl LoadMode {
    /// The mode's name in the API and the audit log.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Preview => "preview",
            Self::Create => "create",
            Self::Append => "append",
        }
    }
}

/// The table a load writes, by name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct LoadTarget {
    /// The catalog.
    pub catalog: String,
    /// The schema.
    pub schema: String,
    /// The table.
    pub table: String,
}

/// One column to load.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct LoadColumn {
    /// The column's name, in the file and in the table.
    pub name: String,
    /// `string`, `bigint`, `int`, `double`, `boolean`, `date`, `timestamp`, `timestamp_ntz` or
    /// `decimal(precision, scale)`.
    #[serde(rename = "type")]
    pub column_type: String,
    /// What a value that does not fit the type does.
    #[serde(default)]
    pub misfit: LoadMisfit,
}

/// What a value that does not fit its column's type does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum LoadMisfit {
    /// The load fails, and nothing is written.
    #[default]
    Fail,
    /// The value is loaded as null.
    Empty,
}

/// A load whose fields were all checked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Load {
    pub(super) compute: String,
    pub(super) volume: Uuid,
    pub(super) path: FilePath,
    pub(super) version: VersionName,
    pub(super) format: FileFormat,
    pub(super) work: Work,
}

/// What a load does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Work {
    Preview,
    Create(Destination),
    Append(Destination),
}

impl Work {
    pub(super) const fn mode(&self) -> LoadMode {
        match self {
            Self::Preview => LoadMode::Preview,
            Self::Create(_) => LoadMode::Create,
            Self::Append(_) => LoadMode::Append,
        }
    }

    /// Where the rows go; `None` for a preview.
    pub(super) const fn destination(&self) -> Option<&Destination> {
        match self {
            Self::Preview => None,
            Self::Create(to) | Self::Append(to) => Some(to),
        }
    }
}

/// The table and the columns of a load that writes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Destination {
    pub(super) catalog: Name,
    pub(super) schema: Name,
    pub(super) table: Name,
    pub(super) columns: Vec<Column>,
}

impl Destination {
    /// `catalog.schema.table`, for the audit log.
    pub(super) fn full_name(&self) -> String {
        format!(
            "{}.{}.{}",
            self.catalog.name, self.schema.name, self.table.name
        )
    }
}

/// How the engine reads the file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileFormat {
    /// Text with a separator.
    Csv {
        /// Whether the first line holds the names.
        header: bool,
        /// The character between two values.
        separator: char,
        /// The text's encoding.
        encoding: LoadEncoding,
        /// Whether a quoted value may hold a line break.
        multi_line: bool,
    },
    /// JSON.
    Json {
        /// Whether the file is one document.
        multi_line: bool,
    },
    /// Parquet.
    Parquet,
}

/// One checked column.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Column {
    /// Its name.
    pub name: String,
    /// Its type.
    pub column_type: ColumnType,
    /// What a value that does not fit does.
    pub misfit: LoadMisfit,
}

/// The types a load gives a column.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColumnType {
    /// Text.
    String,
    /// A 64-bit whole number.
    BigInt,
    /// A 32-bit whole number.
    Int,
    /// A 64-bit floating point number.
    Double,
    /// True or false.
    Boolean,
    /// A day.
    Date,
    /// A moment.
    Timestamp,
    /// A date and a time of day, without a time zone.
    TimestampNtz,
    /// An exact number.
    Decimal {
        /// Digits in all, 1 to 38.
        precision: u8,
        /// Digits after the point, at most `precision`.
        scale: u8,
    },
}

impl ColumnType {
    /// Reads a type's name, in any case; `None` for a nested type and for any other text.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim().to_ascii_lowercase();
        Some(match text.as_str() {
            "string" => Self::String,
            "bigint" => Self::BigInt,
            "int" => Self::Int,
            "double" => Self::Double,
            "boolean" => Self::Boolean,
            "date" => Self::Date,
            "timestamp" => Self::Timestamp,
            "timestamp_ntz" => Self::TimestampNtz,
            _ => {
                let digits = text.strip_prefix("decimal")?.trim_start();
                let (precision, scale) = digits
                    .strip_prefix('(')?
                    .strip_suffix(')')?
                    .split_once(',')?;
                let (precision, scale) = (digits_of(precision)?, digits_of(scale)?);
                if !(1..=MAX_PRECISION).contains(&precision) || scale > precision {
                    return None;
                }
                Self::Decimal { precision, scale }
            }
        })
    }

    /// The type of an Iceberg schema's name; `None` for one no load writes to, such as `float`.
    pub(super) fn of_iceberg(name: &str) -> Option<Self> {
        match name {
            "long" => Some(Self::BigInt),
            "timestamptz" => Some(Self::Timestamp),
            "timestamp" => Some(Self::TimestampNtz),
            // Both are Spark's words, and no Iceberg type.
            "bigint" | "timestamp_ntz" => None,
            other => Self::parse(other),
        }
    }

    /// The type's name in an Iceberg schema.
    pub(super) fn iceberg(self) -> String {
        match self {
            Self::String => "string".to_owned(),
            Self::BigInt => "long".to_owned(),
            Self::Int => "int".to_owned(),
            Self::Double => "double".to_owned(),
            Self::Boolean => "boolean".to_owned(),
            Self::Date => "date".to_owned(),
            Self::Timestamp => "timestamptz".to_owned(),
            Self::TimestampNtz => "timestamp".to_owned(),
            Self::Decimal { precision, scale } => format!("decimal({precision}, {scale})"),
        }
    }
}

/// A whole number of one or two digits; `u8::from_str` alone would take a sign.
fn digits_of(text: &str) -> Option<u8> {
    let text = text.trim();
    (text.len() <= 2 && text.bytes().all(|byte| byte.is_ascii_digit()))
        .then(|| text.parse().ok())
        .flatten()
}

/// The load `request` asks for.
///
/// # Errors
/// `invalid_request` naming the first field that is wrong, or every wrong column.
pub(super) fn checked(request: TableLoadRequest) -> Result<Load, ApiError> {
    if request.compute.is_empty() {
        return Err(refused(REFUSED, "compute", "names the compute to use"));
    }
    let volume = request
        .source
        .volume
        .parse::<VolumeId>()
        .map_err(|_| refused(REFUSED, "source.volume", "is not a volume's id"))?
        .as_uuid();
    let path = FilePath::new(&request.source.path).map_err(|error| path_refusal(&error))?;
    let version = VersionName::parse(&request.source.version)
        .ok_or_else(|| refused(REFUSED, "source.version", "is not a version's name"))?;
    let format = format_of(&request.format)?;
    let work = match request.mode {
        LoadMode::Preview => {
            for (given, field) in [
                (request.target.is_some(), "target"),
                (request.columns.is_some(), "columns"),
            ] {
                if given {
                    return Err(refused(REFUSED, field, "a preview writes no table"));
                }
            }
            Work::Preview
        }
        LoadMode::Create => Work::Create(destination(request.target, request.columns)?),
        LoadMode::Append => Work::Append(destination(request.target, request.columns)?),
    };
    Ok(Load {
        compute: request.compute,
        volume,
        path,
        version,
        format,
        work,
    })
}

fn format_of(format: &LoadFormat) -> Result<FileFormat, ApiError> {
    Ok(match format {
        LoadFormat::Csv {
            header,
            separator,
            encoding,
            multi_line,
        } => {
            let mut characters = separator.chars();
            // A quote, a backslash or a line break already means something in the file.
            let separator = match (characters.next(), characters.next()) {
                (Some(one), None) if !matches!(one, '"' | '\\' | '\n' | '\r' | '\0') => one,
                _ => {
                    return Err(refused(
                        REFUSED,
                        "format.separator",
                        "is one character, and not a quote, a backslash or a line break",
                    ));
                }
            };
            FileFormat::Csv {
                header: *header,
                separator,
                encoding: *encoding,
                multi_line: *multi_line,
            }
        }
        LoadFormat::Json { multi_line } => FileFormat::Json {
            multi_line: *multi_line,
        },
        LoadFormat::Parquet {} => FileFormat::Parquet,
    })
}

fn destination(
    target: Option<LoadTarget>,
    columns: Option<Vec<LoadColumn>>,
) -> Result<Destination, ApiError> {
    let target = target.ok_or_else(|| refused(REFUSED, "target", "names the table to write"))?;
    let columns = columns
        .filter(|columns| !columns.is_empty())
        .ok_or_else(|| refused(REFUSED, "columns", "lists the columns to load"))?;
    let name = |level, field: &str, text: &str| {
        Name::new(level, text).map_err(|error| refused(REFUSED, field, &error.to_string()))
    };
    let looked_up = |text: &str| Name::lookup(text).filter(|_| !text.is_empty());
    Ok(Destination {
        // The catalog and the schema are looked up and not made: a reserved name such as `workspace` is one to look up.
        catalog: looked_up(&target.catalog)
            .ok_or_else(|| refused(REFUSED, "target.catalog", "is not a catalog's name"))?,
        schema: looked_up(&target.schema)
            .ok_or_else(|| refused(REFUSED, "target.schema", "is not a schema's name"))?,
        table: name(NameLevel::Object, "target.table", &target.table)?,
        columns: checked_columns(columns)?,
    })
}

fn checked_columns(columns: Vec<LoadColumn>) -> Result<Vec<Column>, ApiError> {
    if columns.len() > MAX_COLUMNS {
        return Err(refused(
            REFUSED,
            "columns",
            &format!("has more than {MAX_COLUMNS} columns"),
        ));
    }
    let mut problems = Vec::new();
    let mut names = HashSet::with_capacity(columns.len());
    let mut checked = Vec::with_capacity(columns.len());
    for (index, column) in columns.into_iter().enumerate() {
        let mut problem = |part: &str, problem: String| {
            problems.push(FieldProblem {
                field: format!("columns[{index}].{part}"),
                problem,
            });
        };
        if column.name.is_empty()
            || column.name.chars().count() > MAX_COLUMN_NAME
            || column.name.chars().any(char::is_control)
        {
            problem(
                "name",
                format!("is 1 to {MAX_COLUMN_NAME} characters, none of them a control character"),
            );
            continue;
        }
        if !names.insert(name_key(&column.name)) {
            problem(
                "name",
                format!("column {:?} is in the list twice", column.name),
            );
        }
        let Some(column_type) = ColumnType::parse(&column.column_type) else {
            problem("type", format!("of column {:?} {TYPES}", column.name));
            continue;
        };
        checked.push(Column {
            name: column.name,
            column_type,
            misfit: column.misfit,
        });
    }
    if problems.is_empty() {
        Ok(checked)
    } else {
        Err(ApiError::invalid_fields(REFUSED, problems))
    }
}

#[cfg(test)]
mod tests {
    #![expect(clippy::expect_used, reason = "tests")]

    use serde_json::{Value, json};

    use super::*;

    fn body(extra: &Value) -> Value {
        let mut body = json!({
            "compute": "small",
            "source": {
                "volume": VolumeId::from_uuid(Uuid::from_u128(7)).to_string(),
                "path": "in/people.csv",
                "version": "s3",
            },
            "format": {"type": "csv"},
            "mode": "append",
            "target": {"catalog": "main", "schema": "s", "table": "people"},
            "columns": [{"name": "id", "type": "bigint"}],
        });
        for (key, value) in extra.as_object().expect("an object") {
            body[key] = value.clone();
        }
        body
    }

    fn read(extra: &Value) -> Result<Load, String> {
        let request: TableLoadRequest =
            serde_json::from_value(body(extra)).map_err(|error| format!("serde: {error}"))?;
        checked(request).map_err(|error| {
            serde_json::to_string(&error.into_envelope(krishiv_platform_api::new_support_id()))
                .expect("an envelope")
        })
    }

    #[test]
    fn a_csv_append_has_defaults() {
        let load = read(&json!({})).expect("a load");
        assert_eq!(load.volume, Uuid::from_u128(7));
        assert_eq!(load.version, VersionName::Seq(3));
        assert_eq!(
            load.format,
            FileFormat::Csv {
                header: true,
                separator: ',',
                encoding: LoadEncoding::Utf8,
                multi_line: false,
            }
        );
        assert_eq!(load.work.mode(), LoadMode::Append);
        let destination = load.work.destination().expect("a target");
        assert_eq!(destination.full_name(), "main.s.people");
        assert_eq!(
            destination.columns,
            [Column {
                name: "id".to_owned(),
                column_type: ColumnType::BigInt,
                misfit: LoadMisfit::Fail,
            }]
        );
    }

    #[test]
    fn a_preview_takes_no_table_and_no_columns() {
        let none = json!({"mode": "preview", "target": null, "columns": null});
        let load = read(&none).expect("a preview");
        assert_eq!(load.work, Work::Preview);
        assert!(load.work.destination().is_none());
        let with = read(&json!({"mode": "preview", "columns": null})).expect_err("a target");
        assert!(with.contains("\"target\""), "{with}");
        let with = read(&json!({"mode": "preview", "target": null})).expect_err("columns");
        assert!(with.contains("\"columns\""), "{with}");
    }

    #[test]
    fn a_load_that_writes_needs_a_table_and_columns() {
        for mode in ["create", "append"] {
            for field in ["target", "columns"] {
                let refusal = read(&json!({"mode": mode, field: null})).expect_err("missing");
                assert!(refusal.contains(field), "{refusal}");
            }
            let refusal = read(&json!({"mode": mode, "columns": []})).expect_err("no column");
            assert!(refusal.contains("columns"), "{refusal}");
        }
    }

    #[test]
    fn a_wrong_field_is_named() {
        let source = |volume: &str, path: &str, version: &str| json!({"source": {"volume": volume, "path": path, "version": version}});
        let volume = VolumeId::from_uuid(Uuid::from_u128(7)).to_string();
        for (extra, field) in [
            (json!({"compute": ""}), "compute"),
            (source("tbl_1", "a", "s1"), "source.volume"),
            (source(&volume, "../a", "s1"), "path"),
            (source(&volume, "", "s1"), "path"),
            (source(&volume, "a", "3"), "source.version"),
            (
                json!({"target": {"catalog": "a\u{0}", "schema": "s", "table": "t"}}),
                "target.catalog",
            ),
            (
                json!({"target": {"catalog": "a", "schema": "s\u{0}", "table": "t"}}),
                "target.schema",
            ),
            (
                json!({"target": {"catalog": "a", "schema": "s", "table": "__t"}}),
                "target.table",
            ),
        ] {
            let refusal = read(&extra).expect_err("refused");
            assert!(refusal.contains(&format!("\"{field}\"")), "{refusal}");
        }
        for separator in ["", ";;", "\"", "\\", "\n"] {
            let refusal = read(&json!({"format": {"type": "csv", "separator": separator}}))
                .expect_err("a separator");
            assert!(refusal.contains("format.separator"), "{refusal}");
        }
    }

    #[test]
    fn an_unknown_option_is_refused() {
        for format in [
            json!({"type": "csv", "path": "/etc/passwd"}),
            json!({"type": "json", "separator": ","}),
            json!({"type": "parquet", "mergeSchema": true}),
            json!({"type": "orc"}),
        ] {
            let refusal = read(&json!({ "format": format })).expect_err("an option");
            assert!(refusal.starts_with("serde: "), "{refusal}");
        }
        assert!(read(&json!({"mode": "replace"})).is_err());
        assert!(read(&json!({"sql": "SELECT 1"})).is_err());
    }

    #[test]
    fn types_are_from_the_list() {
        for (text, wanted, iceberg) in [
            ("string", ColumnType::String, "string"),
            ("BIGINT", ColumnType::BigInt, "long"),
            ("int", ColumnType::Int, "int"),
            ("double", ColumnType::Double, "double"),
            ("boolean", ColumnType::Boolean, "boolean"),
            ("date", ColumnType::Date, "date"),
            ("timestamp", ColumnType::Timestamp, "timestamptz"),
            ("timestamp_ntz", ColumnType::TimestampNtz, "timestamp"),
            (
                "decimal(38, 0)",
                ColumnType::Decimal {
                    precision: 38,
                    scale: 0,
                },
                "decimal(38, 0)",
            ),
        ] {
            assert_eq!(ColumnType::parse(text), Some(wanted), "{text}");
            assert_eq!(wanted.iceberg(), iceberg);
        }
        for text in [
            "",
            "decimal",
            "decimal(39, 0)",
            "decimal(0, 0)",
            "decimal(4, 5)",
            "decimal(+4, 2)",
            "decimal(4)",
            "array<int>",
            "struct<a: int>",
            "string) -- ",
        ] {
            assert_eq!(ColumnType::parse(text), None, "{text}");
        }
    }

    #[test]
    fn every_wrong_column_is_named() {
        let refusal = read(&json!({"columns": [
            {"name": "ok", "type": "int"},
            {"name": "OK", "type": "int"},
            {"name": "tags", "type": "array<string>"},
            {"name": "", "type": "int"},
            {"name": "a\nb", "type": "int"},
        ]}))
        .expect_err("columns");
        for part in [
            "columns[1].name",
            "columns[2].type",
            "tags",
            "columns[3].name",
            "columns[4].name",
        ] {
            assert!(refusal.contains(part), "{part}: {refusal}");
        }
        assert!(!refusal.contains("columns[0]"), "{refusal}");
        let many: Vec<Value> = (0..=MAX_COLUMNS)
            .map(|index| json!({"name": format!("c{index}"), "type": "int"}))
            .collect();
        let refusal = read(&json!({ "columns": many })).expect_err("too many");
        assert!(refusal.contains("more than 2000"), "{refusal}");
    }
}
