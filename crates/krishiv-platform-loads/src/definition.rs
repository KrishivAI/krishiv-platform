// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The definition of an `ingest` task.
//!
//! Unknown keys are refused, so a typo is an error and not a silently ignored field. [`IngestDefinition::check`] finds
//! every problem at once, each with the JSON pointer of the field below the task.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::load::Settings;
use crate::overlap::Overlap;

/// Most streams in one task.
pub const MAX_STREAMS: usize = 1_000;

/// Most bytes in a source object's name. The name is part of the key of the loads a stream has issued.
pub const MAX_TABLE_BYTES: usize = 512;

/// Most bytes in a file's path. The path is the source object's name of a stream that reads a volume.
pub const MAX_PATH_BYTES: usize = 1_024;

/// What an `ingest` task loads, and where to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IngestDefinition {
    /// Where the rows come from.
    pub source: Source,
    /// The target schema as `catalog.schema`. A stream's table has the last part of its source name.
    pub into: String,
    /// The streams; each loads one object of the source.
    pub streams: Vec<Stream>,
    /// What a changed source schema does.
    #[serde(default)]
    pub schema_changes: SchemaChanges,
    /// Refused: a batch load cannot see a delete.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deletes: Option<serde_json::Value>,
    /// Refused, as `deletes`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub history: Option<serde_json::Value>,
}

/// The source of a task: a connection, a registered database or a volume, exactly one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Source {
    /// The connection's name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connection: Option<String>,
    /// The catalog of a registered database, whose tables the streams copy.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub catalog: Option<String>,
    /// The volume as `catalog.schema.volume`, whose files the streams read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub volume: Option<String>,
}

impl Source {
    /// What the streams read, when the source names exactly one thing.
    fn kind(&self) -> Option<Kind<'_>> {
        match (
            self.connection.as_deref(),
            self.catalog.as_deref(),
            self.volume.as_deref(),
        ) {
            (Some(name), None, None) => Some(Kind::Connection(name)),
            (None, Some(name), None) => Some(Kind::Catalog(name)),
            (None, None, Some(name)) => Some(Kind::Volume(name)),
            _ => None,
        }
    }
}

/// The one thing a source names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind<'a> {
    Connection(&'a str),
    Catalog(&'a str),
    Volume(&'a str),
}

/// One stream of a task.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Stream {
    /// With a connection or a catalog, the object's name in the source, such as `public.orders`. With a volume, the
    /// name of the stream's table.
    pub table: String,
    /// The file to read, from the volume's root. Only with a volume.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// The file's format. Only with a volume.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub format: Option<FileFormat>,
    /// CSV: whether the first line holds the columns' names; `true` when left out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub header: Option<bool>,
    /// CSV: the one character between two values; a comma when left out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub separator: Option<String>,
    /// CSV: the text's encoding; UTF-8 when left out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub encoding: Option<Encoding>,
    /// CSV and JSON: whether a value may go over lines; `false` when left out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub multi_line: Option<bool>,
    /// How its rows are loaded.
    pub mode: Mode,
    /// The column that grows with new rows; `append` needs it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
    /// How far each load reads back for rows that came late; needs `key`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overlap: Option<Overlap>,
    /// The columns that tell two rows apart.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub key: Vec<String>,
    /// Says that rows which come late may be missed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub late_rows: Option<LateRows>,
}

impl Stream {
    /// The settings that a position belongs to.
    #[must_use]
    pub fn settings(&self) -> Settings {
        Settings {
            mode: self.mode,
            cursor: self.cursor.clone(),
        }
    }

    /// The name of the stream's table in the target schema.
    #[must_use]
    pub fn target(&self) -> &str {
        self.table.rsplit('.').next().unwrap_or(&self.table)
    }
}

/// The format of a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileFormat {
    /// Text with a separator.
    Csv,
    /// JSON.
    Json,
    /// Parquet.
    Parquet,
}

/// The encoding of a text file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Encoding {
    /// UTF-8.
    Utf8,
    /// ISO 8859-1.
    Latin1,
    /// UTF-16.
    Utf16,
}

/// How a stream's rows are loaded.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    /// Everything is read and replaces the table.
    Full,
    /// Rows above the last position are added.
    Append,
    /// Changed rows are updated by key. Refused until the engine has `MERGE`.
    Merge,
}

/// What `append` does about rows that come late: a lower cursor value that is committed after a higher one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LateRows {
    /// They may be missed, and the user knows.
    Accepted,
}

/// What a changed source schema does.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SchemaChanges {
    /// A new column is added to the table.
    #[default]
    Add,
    /// Values that do not fit go to the rescue column.
    Rescue,
    /// The stream fails.
    Fail,
}

/// A problem of a definition, at a JSON pointer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Problem {
    /// The field's JSON pointer, from the task's definition.
    pub pointer: String,
    /// What is wrong, in the platform's words.
    pub message: String,
}

/// Whether `name` is `count` non-empty names with dots between them.
fn names(name: &str, count: usize) -> bool {
    name.split('.').count() == count && name.split('.').all(|part| !part.trim().is_empty())
}

impl IngestDefinition {
    /// Every problem of the definition; empty when it can be saved.
    #[must_use]
    pub fn check(&self) -> Vec<Problem> {
        let mut problems = Vec::new();
        let mut at = |pointer: String, message: &str| {
            problems.push(Problem {
                pointer,
                message: message.to_owned(),
            });
        };
        // Without exactly one, the source's own problem says enough; the streams are not judged by it.
        let source = self.source.kind();
        match source {
            Some(Kind::Connection(name)) if name.trim().is_empty() => {
                at("/source/connection".to_owned(), "name a connection");
            }
            Some(Kind::Catalog(name)) if !names(name, 1) => at(
                "/source/catalog".to_owned(),
                "name the catalog of a registered database",
            ),
            Some(Kind::Volume(name)) if !names(name, 3) => at(
                "/source/volume".to_owned(),
                "name the volume as `catalog.schema.volume`",
            ),
            Some(_) => {}
            None => at(
                "/source".to_owned(),
                "name a `connection`, a `catalog` or a `volume`, exactly one",
            ),
        }
        if !names(&self.into, 2) {
            at(
                "/into".to_owned(),
                "name the target schema as `catalog.schema`",
            );
        }
        for (field, value) in [("deletes", &self.deletes), ("history", &self.history)] {
            if value.is_some() {
                at(
                    format!("/{field}"),
                    "a batch load does not see deleted or earlier rows; this needs change data capture (CDC)",
                );
            }
        }
        if self.streams.is_empty() {
            at("/streams".to_owned(), "name at least one stream");
        }
        if self.streams.len() > MAX_STREAMS {
            at(
                "/streams".to_owned(),
                &format!("a task has at most {MAX_STREAMS} streams"),
            );
        }
        let mut targets: BTreeMap<String, &str> = BTreeMap::new();
        for (i, stream) in self.streams.iter().enumerate() {
            let mut stream_at =
                |field: &str, message: &str| at(format!("/streams/{i}/{field}"), message);
            if stream.table.split('.').any(|part| part.trim().is_empty()) {
                stream_at("table", "name the source's table, such as `public.orders`");
            } else if matches!(source, Some(Kind::Catalog(_))) && !names(&stream.table, 2) {
                stream_at(
                    "table",
                    "name the source's table as `schema.table`, such as `public.orders`",
                );
            } else if matches!(source, Some(Kind::Volume(_))) && stream.table.contains('.') {
                stream_at(
                    "table",
                    "give the target table's name alone, such as `orders`",
                );
            } else if stream.table.len() > MAX_TABLE_BYTES {
                stream_at(
                    "table",
                    &format!("a table name has at most {MAX_TABLE_BYTES} bytes"),
                );
            } else if let Some(other) =
                targets.insert(stream.target().to_lowercase(), &stream.table)
            {
                stream_at(
                    "table",
                    &format!(
                        "`{other}` loads into the same table; use another task with another `into`"
                    ),
                );
            }
            stream.check(&mut stream_at);
            match source {
                Some(Kind::Volume(_)) => stream.check_file(&mut stream_at),
                Some(_) => stream.check_no_file(&mut stream_at),
                None => {}
            }
        }
        problems
    }
}

impl Stream {
    /// The fields that only a stream of a volume has, and whether they are set.
    fn file_fields(&self) -> [(&'static str, bool); 6] {
        [
            ("path", self.path.is_some()),
            ("format", self.format.is_some()),
            ("header", self.header.is_some()),
            ("separator", self.separator.is_some()),
            ("encoding", self.encoding.is_some()),
            ("multi_line", self.multi_line.is_some()),
        ]
    }

    fn check_no_file(&self, at: &mut impl FnMut(&str, &str)) {
        for (field, set) in self.file_fields() {
            if set {
                at(field, "only a stream that reads a volume has this");
            }
        }
    }

    fn check_file(&self, at: &mut impl FnMut(&str, &str)) {
        match self.path.as_deref() {
            None => at("path", "name the file in the volume"),
            Some(path) if path.len() > MAX_PATH_BYTES => at(
                "path",
                &format!("a path has at most {MAX_PATH_BYTES} bytes"),
            ),
            Some(path)
                if path.contains(['*', '?'])
                    || path.split('/').any(|part| part.trim().is_empty()) =>
            {
                at(
                    "path",
                    "name one file from the volume's root, such as `orders/orders.csv`; folders and patterns are not \
                     read",
                );
            }
            Some(_) => {}
        }
        let Some(format) = self.format else {
            at("format", "say `csv`, `json` or `parquet`");
            return;
        };
        for (field, set) in self.file_fields().into_iter().skip(2) {
            let used = match format {
                FileFormat::Csv => true,
                FileFormat::Json => field == "multi_line",
                FileFormat::Parquet => false,
            };
            if set && !used {
                at(field, "this format does not use this");
            }
        }
        if format == FileFormat::Csv
            && self.separator.as_ref().is_some_and(|s| {
                s.chars().count() != 1 || s.contains(['"', '\\', '\n', '\r', '\0'])
            })
        {
            at(
                "separator",
                "give one character, but no quote, backslash or line end",
            );
        }
    }

    fn check(&self, at: &mut impl FnMut(&str, &str)) {
        if self.cursor.as_ref().is_some_and(|c| c.trim().is_empty()) {
            at("cursor", "name a column");
        }
        for (i, column) in self.key.iter().enumerate() {
            if column.trim().is_empty() {
                at(&format!("key/{i}"), "name a column");
            } else if self.key.iter().take(i).any(|c| c == column) {
                at(&format!("key/{i}"), "this column is in the key already");
            }
        }
        match self.mode {
            Mode::Merge => at(
                "mode",
                "`merge` is not available yet; use `full` for a table whose rows change",
            ),
            Mode::Full => {
                for (field, set) in [
                    ("cursor", self.cursor.is_some()),
                    ("overlap", self.overlap.is_some()),
                    ("key", !self.key.is_empty()),
                    ("late_rows", self.late_rows.is_some()),
                ] {
                    if set {
                        at(
                            field,
                            "a `full` load reads everything and does not use this",
                        );
                    }
                }
            }
            Mode::Append => {
                if self.cursor.is_none() {
                    at(
                        "cursor",
                        "`append` needs the column that grows with new rows",
                    );
                }
                if self.overlap.is_some() && self.key.is_empty() {
                    at(
                        "key",
                        "`overlap` reads rows again and needs a `key` to leave out those the table has",
                    );
                }
                if self.overlap.is_none() && self.late_rows.is_none() {
                    at(
                        "overlap",
                        "a row can be committed after one with a higher cursor value; set `overlap` and `key`, or \
                         `late_rows: accepted` if such rows may be missed",
                    );
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;

    fn pointers(streams: &Value) -> Result<Vec<String>, serde_json::Error> {
        let definition: IngestDefinition = serde_json::from_value(json!({
            "source": {"connection": "shop_db"}, "into": "main.shop", "streams": streams,
        }))?;
        Ok(definition.check().into_iter().map(|p| p.pointer).collect())
    }

    #[test]
    fn full_and_append_streams_are_valid() -> Result<(), serde_json::Error> {
        let found = pointers(&json!([
            {"table": "public.orders", "mode": "append", "cursor": "id", "overlap": 500, "key": ["id"]},
            {"table": "public.visits", "mode": "append", "cursor": "at", "overlap": "10m", "key": ["id"]},
            {"table": "public.events", "mode": "append", "cursor": "id", "late_rows": "accepted"},
            {"table": "countries", "mode": "full"},
        ]))?;
        assert_eq!(found, Vec::<String>::new());
        Ok(())
    }

    #[test]
    fn append_needs_a_cursor_and_an_answer_about_late_rows() -> Result<(), serde_json::Error> {
        assert_eq!(
            pointers(&json!([{"table": "a", "mode": "append"}]))?,
            ["/streams/0/cursor", "/streams/0/overlap"]
        );
        assert_eq!(
            pointers(&json!([{"table": "a", "mode": "append", "cursor": "id", "overlap": 5}]))?,
            ["/streams/0/key"]
        );
        Ok(())
    }

    #[test]
    fn full_refuses_what_it_would_ignore_and_merge_is_refused() -> Result<(), serde_json::Error> {
        assert_eq!(
            pointers(&json!([
                {"table": "a", "mode": "full", "cursor": "id", "overlap": 5, "key": ["id"], "late_rows": "accepted"},
                {"table": "b", "mode": "merge", "key": ["id"]},
            ]))?,
            [
                "/streams/0/cursor",
                "/streams/0/overlap",
                "/streams/0/key",
                "/streams/0/late_rows",
                "/streams/1/mode"
            ]
        );
        Ok(())
    }

    #[test]
    fn two_streams_never_share_a_table() -> Result<(), serde_json::Error> {
        assert_eq!(
            pointers(&json!([
                {"table": "public.orders", "mode": "full"},
                {"table": "old.Orders", "mode": "full"},
                {"table": "public.", "mode": "full"},
            ]))?,
            ["/streams/1/table", "/streams/2/table"]
        );
        Ok(())
    }

    #[test]
    fn a_key_names_each_column_once() -> Result<(), serde_json::Error> {
        assert_eq!(
            pointers(&json!([
                {"table": "a", "mode": "append", "cursor": "id", "overlap": 5, "key": ["id", "", "id"]},
            ]))?,
            ["/streams/0/key/1", "/streams/0/key/2"]
        );
        Ok(())
    }

    #[test]
    fn the_task_s_own_fields_have_pointers_and_deletes_names_cdc() -> Result<(), serde_json::Error>
    {
        let definition: IngestDefinition = serde_json::from_value(json!({
            "source": {"connection": ""}, "into": "shop", "streams": [], "deletes": "soft", "history": true,
        }))?;
        let problems = definition.check();
        let pointers: Vec<&str> = problems.iter().map(|p| p.pointer.as_str()).collect();
        assert_eq!(
            pointers,
            [
                "/source/connection",
                "/into",
                "/deletes",
                "/history",
                "/streams"
            ]
        );
        assert!(
            problems
                .iter()
                .filter(|p| p.pointer == "/deletes" || p.pointer == "/history")
                .all(|p| p.message.contains("CDC"))
        );
        Ok(())
    }

    #[test]
    fn the_number_of_streams_is_bounded() -> Result<(), serde_json::Error> {
        let streams = |n: usize| -> Value {
            (0..n)
                .map(|i| json!({"table": format!("t{i}"), "mode": "full"}))
                .collect()
        };
        assert_eq!(pointers(&streams(MAX_STREAMS))?, Vec::<String>::new());
        assert_eq!(pointers(&streams(MAX_STREAMS + 1))?, ["/streams"]);
        Ok(())
    }

    #[test]
    fn a_table_name_is_bounded() -> Result<(), serde_json::Error> {
        let stream = |bytes: usize| json!([{"table": "t".repeat(bytes), "mode": "full"}]);
        assert_eq!(pointers(&stream(MAX_TABLE_BYTES))?, Vec::<String>::new());
        assert_eq!(
            pointers(&stream(MAX_TABLE_BYTES + 1))?,
            ["/streams/0/table"]
        );
        Ok(())
    }

    fn of(source: &Value, stream: &Value) -> Result<Vec<String>, serde_json::Error> {
        let definition: IngestDefinition = serde_json::from_value(json!({
            "source": source, "into": "main.shop", "streams": [stream],
        }))?;
        Ok(definition.check().into_iter().map(|p| p.pointer).collect())
    }

    #[test]
    fn a_source_is_a_connection_a_catalog_or_a_volume() -> Result<(), serde_json::Error> {
        let stream = json!({"table": "a", "mode": "full"});
        for source in [
            json!({}),
            json!({"connection": "c", "volume": "a.b.c"}),
            json!({"catalog": "crm", "volume": "a.b.c"}),
            json!({"catalog": "crm", "connection": "c"}),
        ] {
            assert_eq!(of(&source, &stream)?, ["/source"]);
        }
        let orders = json!({"table": "public.orders", "mode": "full"});
        for catalog in ["", " ", "crm.public"] {
            assert_eq!(
                of(&json!({"catalog": catalog}), &orders)?,
                ["/source/catalog"]
            );
        }
        for volume in ["", "landing", "main.raw", "main..landing", "a.b.c.d"] {
            let stream = json!({"table": "a", "mode": "full", "path": "a.csv", "format": "csv"});
            assert_eq!(of(&json!({"volume": volume}), &stream)?, ["/source/volume"]);
        }
        Ok(())
    }

    #[test]
    fn a_stream_of_a_catalog_names_a_schema_and_a_table() -> Result<(), serde_json::Error> {
        let source = json!({"catalog": "crm"});
        assert_eq!(
            of(&source, &json!({"table": "public.orders", "mode": "full"}))?,
            Vec::<String>::new()
        );
        for table in ["orders", "crm.public.orders"] {
            assert_eq!(
                of(&source, &json!({"table": table, "mode": "full"}))?,
                ["/streams/0/table"]
            );
        }
        assert_eq!(
            of(
                &source,
                &json!({"table": "public.orders", "mode": "full", "path": "a.csv", "format": "csv"})
            )?,
            ["/streams/0/path", "/streams/0/format"]
        );
        Ok(())
    }

    #[test]
    fn a_volume_stream_names_one_file_and_its_format() -> Result<(), serde_json::Error> {
        let source = json!({"volume": "main.raw.landing"});
        for stream in [
            json!({"table": "orders", "mode": "full", "path": "orders/orders.csv", "format": "csv",
                   "header": false, "separator": ";", "encoding": "latin1", "multi_line": true}),
            json!({"table": "orders", "mode": "full", "path": "o.json", "format": "json", "multi_line": true}),
            json!({"table": "orders", "mode": "append", "cursor": "id", "late_rows": "accepted",
                   "path": "o.parquet", "format": "parquet"}),
        ] {
            assert_eq!(of(&source, &stream)?, Vec::<String>::new());
        }
        assert_eq!(
            of(&source, &json!({"table": "orders", "mode": "full"}))?,
            ["/streams/0/path", "/streams/0/format"]
        );
        for path in ["", "/a.csv", "a/", "a//b.csv", "a/*.csv", "a?.csv"] {
            let stream = json!({"table": "o", "mode": "full", "path": path, "format": "csv"});
            assert_eq!(of(&source, &stream)?, ["/streams/0/path"], "{path}");
        }
        let long = json!({"table": "o", "mode": "full", "path": "p".repeat(MAX_PATH_BYTES + 1), "format": "csv"});
        assert_eq!(of(&source, &long)?, ["/streams/0/path"]);
        assert_eq!(
            of(
                &source,
                &json!({"table": "public.orders", "mode": "full", "path": "a.csv", "format": "csv"})
            )?,
            ["/streams/0/table"]
        );
        Ok(())
    }

    #[test]
    fn options_that_would_be_ignored_are_refused() -> Result<(), serde_json::Error> {
        let source = json!({"volume": "main.raw.landing"});
        assert_eq!(
            of(
                &source,
                &json!({"table": "o", "mode": "full", "path": "o.json", "format": "json",
                                "header": true, "separator": ",", "encoding": "utf8"})
            )?,
            [
                "/streams/0/header",
                "/streams/0/separator",
                "/streams/0/encoding"
            ]
        );
        assert_eq!(
            of(
                &source,
                &json!({"table": "o", "mode": "full", "path": "o.parquet", "format": "parquet",
                                "multi_line": false})
            )?,
            ["/streams/0/multi_line"]
        );
        assert_eq!(
            of(
                &source,
                &json!({"table": "o", "mode": "full", "path": "o.csv", "format": "csv",
                                "separator": "||"})
            )?,
            ["/streams/0/separator"]
        );
        for separator in ["\"", "\\", "\n", "\r", "\0", ""] {
            assert_eq!(
                of(
                    &source,
                    &json!({"table": "o", "mode": "full", "path": "o.csv", "format": "csv",
                                    "separator": separator})
                )?,
                ["/streams/0/separator"],
                "{separator:?}"
            );
        }
        assert_eq!(
            of(
                &json!({"connection": "c"}),
                &json!({"table": "o", "mode": "full", "path": "o.csv",
                                                     "format": "csv"})
            )?,
            ["/streams/0/path", "/streams/0/format"]
        );
        Ok(())
    }

    #[test]
    fn unknown_fields_are_refused() {
        for definition in [
            json!({"source": {"connection": "c"}, "into": "a.b", "streams": [], "mode": "full"}),
            json!({"source": {"connection": "c", "url": "x"}, "into": "a.b", "streams": []}),
            json!({"source": {"connection": "c"}, "into": "a.b", "streams": [{"table": "a", "mode": "full", "keys": []}]}),
        ] {
            assert!(serde_json::from_value::<IngestDefinition>(definition).is_err());
        }
    }
}
