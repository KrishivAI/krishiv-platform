// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! nbformat's texts, which a file may write as one string or as a list of lines.

use serde_json::{Map, Value};

/// The text of a string or of a list of strings; `None` for anything else.
pub(crate) fn joined(value: Value) -> Option<String> {
    match value {
        Value::String(text) => Some(text),
        Value::Array(parts) => parts
            .iter()
            .map(Value::as_str)
            .collect::<Option<Vec<_>>>()
            .map(|parts| parts.concat()),
        _ => None,
    }
}

/// The text as Jupyter writes it: a list of lines, each with its line end.
pub(crate) fn lines(text: &str) -> Value {
    text.split_inclusive('\n').map(Value::from).collect()
}

/// An output whose texts are single strings, the shape a kernel sends them in. JSON data keeps its lists: there a list
/// of strings is a value.
pub(crate) fn with_joined_text(mut output: Value) -> Value {
    if let Some(text) = output.get_mut("text") {
        join(text);
    }
    if let Some(data) = output.get_mut("data").and_then(Value::as_object_mut) {
        join_data(data);
    }
    output
}

fn join_data(data: &mut Map<String, Value>) {
    for (media_type, value) in data.iter_mut() {
        let essence = media_type.split(';').next().unwrap_or_default().trim_end();
        if essence != "application/json" && !essence.ends_with("+json") {
            join(value);
        }
    }
}

fn join(value: &mut Value) {
    if value.is_array()
        && let Some(text) = joined(value.clone())
    {
        *value = text.into();
    }
}
