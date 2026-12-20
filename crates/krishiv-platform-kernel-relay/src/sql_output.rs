// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The result of a SQL cell, as the page writes it.
//!
//! No kernel sees a SQL cell, so the page stores its result. A page can send anything, and the object later reaches
//! other people in a snapshot or a download: the form is closed, with a table, plain text or an error and nothing else.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::{MAX_BODY_BYTES, MAX_CELL_BYTES, MAX_TABLE_ROWS, OutputError};

/// The media type of a result table (Table Schema).
pub const TABLE_MIME: &str = "application/vnd.dataresource+json";

/// The longest statement id.
const MAX_EXECUTION_CHARS: usize = 128;

/// The body of an output write. [`SqlOutput::parse`] is the way to have one.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SqlOutput {
    /// The statement that ran the cell.
    pub execution: String,
    /// The hash of the source it ran ([`krishiv_notebook_format::source_hash`]).
    pub source_hash: String,
    /// Whether the statement has ended.
    pub state: RunState,
    /// The result; empty while it runs and when it was too large.
    pub outputs: Vec<Output>,
    /// The result was larger than a stored output may be.
    #[serde(default)]
    pub too_large: bool,
}

/// Where a SQL cell's run is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunState {
    /// The statement has an id and no result yet.
    Running,
    /// The statement has ended.
    Done,
}

/// One output of a SQL cell, in the form nbformat gives it.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "output_type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Output {
    /// A table or a text.
    DisplayData {
        /// The forms of the result.
        data: DataBundle,
        /// What is known beside it.
        metadata: OutputMetadata,
    },
    /// The statement failed.
    Error {
        /// The error's class.
        ename: String,
        /// Its message.
        evalue: String,
        /// Further lines.
        traceback: Vec<String>,
    },
}

impl std::fmt::Debug for Output {
    /// An error without its message, which may quote the statement or a value.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::DisplayData { data, metadata } => f
                .debug_struct("DisplayData")
                .field("data", data)
                .field("metadata", metadata)
                .finish(),
            Self::Error { .. } => f.debug_struct("Error").finish_non_exhaustive(),
        }
    }
}

/// The forms of a result; at least one is there.
#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DataBundle {
    /// The table ([`TABLE_MIME`]).
    #[serde(
        rename = "application/vnd.dataresource+json",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub table: Option<Table>,
    /// Plain text.
    #[serde(
        rename = "text/plain",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub text: Option<String>,
}

impl std::fmt::Debug for DataBundle {
    /// The sizes in place of the result: results never reach a log.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DataBundle")
            .field("table", &self.table)
            .field("text", &self.text.as_ref().map(String::len))
            .finish_non_exhaustive()
    }
}

/// A result table.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Table {
    /// The columns.
    pub schema: Schema,
    /// The rows: each an object by column name, or a list in the order of the columns (two columns may have one name).
    pub data: Vec<Value>,
}

impl std::fmt::Debug for Table {
    /// The sizes in place of the rows and the names of the columns.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Table")
            .field("columns", &self.schema.fields.len())
            .field("rows", &self.data.len())
            .finish_non_exhaustive()
    }
}

/// A table's columns.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Schema {
    /// The columns, in order.
    pub fields: Vec<Field>,
}

/// A column.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Field {
    /// Its name.
    pub name: String,
    /// Its type, as the page shows it.
    #[serde(rename = "type")]
    pub kind: String,
}

impl std::fmt::Debug for Field {
    /// The type without the name.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Field")
            .field("kind", &self.kind)
            .finish_non_exhaustive()
    }
}

/// The metadata of an output: only Krishiv's own key.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OutputMetadata {
    /// Krishiv's key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub krishiv: Option<TableMetadata>,
}

/// What is known of a table beside its rows.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TableMetadata {
    /// The rows the result has; left out when nobody counted them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_rows: Option<u64>,
}

impl SqlOutput {
    /// Reads and checks a body.
    ///
    /// # Errors
    /// [`OutputError::BodyTooLarge`] before anything is parsed, [`OutputError::Shape`] for a field that is not in the
    /// closed form, [`OutputError::Rule`] for what the fields say together, [`OutputError::OutputsTooLarge`] last.
    pub fn parse(body: &[u8]) -> Result<Self, OutputError> {
        if body.len() > MAX_BODY_BYTES {
            return Err(OutputError::BodyTooLarge);
        }
        let output: Self = serde_json::from_slice(body).map_err(|e| OutputError::shape(&e))?;
        output.check()?;
        Ok(output)
    }

    fn check(&self) -> Result<(), OutputError> {
        if !is_execution(&self.execution) {
            return Err(OutputError::Rule("`execution` is not a statement id"));
        }
        if !is_source_hash(&self.source_hash) {
            return Err(OutputError::Rule(
                "`source_hash` is not a SHA-256 in lower-case hex",
            ));
        }
        if !self.outputs.is_empty() && (self.state == RunState::Running || self.too_large) {
            return Err(OutputError::Rule(
                "`outputs` must be empty while the statement runs and when the result was too large",
            ));
        }
        if self.state == RunState::Running && self.too_large {
            return Err(OutputError::Rule(
                "a statement that still runs has no result that is too large",
            ));
        }
        self.outputs.iter().try_for_each(Output::check)?;
        let size = serde_json::to_vec(&self.outputs)
            .map_err(|e| OutputError::shape(&e))?
            .len();
        if size > MAX_CELL_BYTES {
            return Err(OutputError::OutputsTooLarge);
        }
        Ok(())
    }
}

impl Output {
    fn check(&self) -> Result<(), OutputError> {
        let Self::DisplayData { data, metadata } = self else {
            return Ok(());
        };
        let total = metadata.krishiv.as_ref().and_then(|k| k.total_rows);
        match (&data.table, &data.text, total) {
            (None, None, _) => Err(OutputError::Rule(
                "an output has neither a table nor a text",
            )),
            (None, _, Some(_)) => Err(OutputError::Rule("`total_rows` is there without a table")),
            (None, _, None) => Ok(()),
            (Some(table), _, total) => table.check(total),
        }
    }
}

impl Table {
    fn check(&self, total: Option<u64>) -> Result<(), OutputError> {
        if self.data.len() > MAX_TABLE_ROWS {
            return Err(OutputError::Rule("a table has more than 1,000 rows"));
        }
        if total.is_some_and(|t| u64::try_from(self.data.len()).is_ok_and(|rows| t < rows)) {
            return Err(OutputError::Rule(
                "`total_rows` is less than the rows of the table",
            ));
        }
        let names: std::collections::HashSet<&str> =
            self.schema.fields.iter().map(|f| f.name.as_str()).collect();
        self.data.iter().try_for_each(|row| match row {
            Value::Object(row) => check_object(row, &names),
            Value::Array(row) if row.len() == self.schema.fields.len() => check_values(row.iter()),
            Value::Array(_) => Err(OutputError::Rule("a row has not one value per column")),
            _ => Err(OutputError::Rule("a row is neither an object nor a list")),
        })
    }
}

fn check_object(
    row: &Map<String, Value>,
    names: &std::collections::HashSet<&str>,
) -> Result<(), OutputError> {
    if row.keys().any(|key| !names.contains(key.as_str())) {
        return Err(OutputError::Rule("a row has a value of no column"));
    }
    check_values(row.values())
}

fn check_values<'a>(mut values: impl Iterator<Item = &'a Value>) -> Result<(), OutputError> {
    if values.any(|v| v.is_object() || v.is_array()) {
        return Err(OutputError::Rule(
            "a value of a table is an object or a list",
        ));
    }
    Ok(())
}

/// An id as the statement API and Jupyter give them: short, and safe in a header or a log.
pub(crate) fn is_execution(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= MAX_EXECUTION_CHARS
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

pub(crate) fn is_source_hash(hash: &str) -> bool {
    hash.len() == 64 && hash.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    const MARKER: &str = "zebra-marker";

    fn body(outputs: &Value) -> Value {
        json!({"execution": "01J-stmt_1", "source_hash": krishiv_notebook_format::source_hash("select 1"),
               "state": "done", "outputs": outputs})
    }

    fn table(fields: &Value, rows: &Value) -> Value {
        json!([{"output_type": "display_data", "metadata": {},
                "data": {TABLE_MIME: {"schema": {"fields": fields}, "data": rows}}}])
    }

    fn parse(body: &Value) -> Result<SqlOutput, OutputError> {
        SqlOutput::parse(body.to_string().as_bytes())
    }

    fn one_column(rows: &Value) -> Value {
        body(&table(&json!([{"name": "a", "type": "integer"}]), rows))
    }

    #[test]
    fn a_table_a_text_and_an_error_are_taken_as_sent() {
        let outputs = json!([
            {"output_type": "display_data", "metadata": {"krishiv": {"total_rows": 5000}},
             "data": {TABLE_MIME: {"schema": {"fields": [{"name": "a", "type": "integer"}, {"name": "a", "type": "string"}]},
                                   "data": [[1, "x"], [null, true]]},
                      "text/plain": "a  a"}},
            {"output_type": "error", "ename": "E", "evalue": "m", "traceback": ["l"]}
        ]);
        let parsed = parse(&body(&outputs));
        assert_eq!(
            parsed.map(|p| serde_json::to_value(p.outputs).ok()),
            Ok(Some(outputs))
        );
    }

    #[test]
    fn debug_text_never_has_content() -> Result<(), Box<dyn std::error::Error>> {
        let outputs = json!([
            {"output_type": "display_data", "metadata": {},
             "data": {TABLE_MIME: {"schema": {"fields": [{"name": MARKER, "type": "string"}]}, "data": [[MARKER]]},
                      "text/plain": MARKER}},
            {"output_type": "error", "ename": "E", "evalue": MARKER, "traceback": [MARKER]}
        ]);
        let parsed = parse(&body(&outputs))?;
        let sent = format!("{parsed:?}");
        let stored = crate::StoredOutputs::try_from(parsed)?;
        let kept = format!("{stored:?}");
        let cell = krishiv_notebook_format::CellId::parse("c1").ok_or("a cell id")?;
        let shown = format!("{:?}", crate::CellOutput::new(&cell, stored, "v1".into()));
        for text in [sent, kept, shown] {
            assert!(!text.contains(MARKER), "{text}");
        }
        Ok(())
    }

    #[test]
    fn rows_by_name_are_taken() {
        assert!(parse(&one_column(&json!([{"a": 1}, {}]))).is_ok());
    }

    #[test]
    fn what_is_not_in_the_closed_form_is_refused_without_quoting_it() {
        let mut cases = vec![
            body(
                &json!([{"output_type": "display_data", "metadata": {}, "data": {"text/html": MARKER}}]),
            ),
            body(
                &json!([{"output_type": "display_data", "metadata": {}, "data": {"text/plain": [MARKER]}}]),
            ),
            body(
                &json!([{"output_type": "display_data", "metadata": {MARKER: 1}, "data": {"text/plain": "x"}}]),
            ),
            body(
                &json!([{"output_type": "display_data", "metadata": {"krishiv": {MARKER: 1}}, "data": {"text/plain": "x"}}]),
            ),
            body(&json!([{"output_type": "display_data", "metadata": {}, "data": {}}])),
            body(&json!([{"output_type": "stream", "name": "stdout", "text": MARKER}])),
            body(
                &json!([{"output_type": "error", "ename": MARKER, "evalue": "", "traceback": [], "more": MARKER}]),
            ),
            body(&table(&json!([{"name": MARKER, "type": 3}]), &json!([]))),
            body(&table(
                &json!([{"name": "a", "type": "s", "description": MARKER}]),
                &json!([]),
            )),
            one_column(&json!([{"a": {"b": MARKER}}])),
            one_column(&json!([[[MARKER]]])),
            one_column(&json!([[1, MARKER]])),
            one_column(&json!([{MARKER: 1}])),
            one_column(&json!([MARKER])),
        ];
        let mut extra = body(&json!([]));
        extra[MARKER] = json!(1);
        cases.push(extra);
        for case in cases {
            let refused = parse(&case).err().map(|e| format!("{e} {e:?}"));
            assert!(refused.is_some_and(|text| !text.contains(MARKER)), "{case}");
        }
    }

    #[test]
    fn a_table_has_at_most_a_thousand_rows_and_no_smaller_total() {
        let rows = |n: usize| Value::Array(vec![json!([1]); n]);
        assert!(parse(&one_column(&rows(MAX_TABLE_ROWS))).is_ok());
        assert!(matches!(
            parse(&one_column(&rows(MAX_TABLE_ROWS + 1))),
            Err(OutputError::Rule(_))
        ));
        let mut short = one_column(&rows(2));
        short["outputs"][0]["metadata"] = json!({"krishiv": {"total_rows": 1}});
        assert!(matches!(parse(&short), Err(OutputError::Rule(_))));
    }

    #[test]
    fn a_run_without_a_result_has_no_outputs() {
        let text =
            json!([{"output_type": "display_data", "metadata": {}, "data": {"text/plain": "x"}}]);
        for (state, too_large, outputs, ok) in [
            ("running", false, json!([]), true),
            ("done", true, json!([]), true),
            ("done", false, json!([]), true),
            ("running", false, text.clone(), false),
            ("done", true, text, false),
            ("running", true, json!([]), false),
        ] {
            let mut body = body(&outputs);
            body["state"] = json!(state);
            body["too_large"] = json!(too_large);
            assert_eq!(parse(&body).is_ok(), ok, "{state} {too_large} {outputs}");
        }
    }

    #[test]
    fn the_run_is_named_by_an_id_and_a_hash() {
        for (key, value) in [
            ("execution", json!("")),
            ("execution", json!("a/b")),
            ("execution", json!("a".repeat(129))),
            ("source_hash", json!("A".repeat(64))),
            ("source_hash", json!("a".repeat(63))),
        ] {
            let mut body = body(&json!([]));
            body[key] = value;
            assert!(matches!(parse(&body), Err(OutputError::Rule(_))), "{key}");
        }
    }

    #[test]
    fn the_body_and_the_outputs_have_their_own_limits() {
        let text = |n: usize| {
            body(
                &json!([{"output_type": "display_data", "metadata": {}, "data": {"text/plain": "x".repeat(n)}}]),
            )
        };
        assert!(parse(&text(MAX_CELL_BYTES - 1024)).is_ok());
        assert_eq!(
            parse(&text(MAX_CELL_BYTES)),
            Err(OutputError::OutputsTooLarge)
        );
        // Too long and not JSON: the length is looked at first.
        assert_eq!(
            SqlOutput::parse(&vec![b'x'; MAX_BODY_BYTES + 1]),
            Err(OutputError::BodyTooLarge)
        );
    }
}
