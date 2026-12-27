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

/// The source of a task.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Source {
    /// The connection's name.
    pub connection: String,
}

/// One stream of a task.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Stream {
    /// The object's name in the source, such as `public.orders`.
    pub table: String,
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

fn two_names(into: &str) -> bool {
    let mut parts = into.split('.');
    let mut name = || parts.next().is_some_and(|part| !part.trim().is_empty());
    name() && name() && parts.next().is_none()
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
        if self.source.connection.trim().is_empty() {
            at("/source/connection".to_owned(), "name a connection");
        }
        if !two_names(&self.into) {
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
        }
        problems
    }
}

impl Stream {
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
