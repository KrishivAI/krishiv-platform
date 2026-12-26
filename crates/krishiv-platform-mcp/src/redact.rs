// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `inputs_redacted` of an activity row, by field of the tool's input schema: `sql` keeps its
//! shape with every literal as `?` and no comment, another `x-content` field is `{bytes, sha256}`, a field the schema
//! does not name is left out, and a value of another type than the schema says is hashed like content.

use std::fmt::Write as _;

use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

/// The column's bound, in bytes.
const MAX_BYTES: usize = 4096;
/// The longest SQL text or name kept, so the other fields still fit.
const MAX_TEXT: usize = 3000;

/// The lowercase hex SHA-256 of `bytes`.
pub(crate) fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .fold(String::with_capacity(64), |mut out, byte| {
            let _ = write!(out, "{byte:02x}");
            out
        })
}

fn hashed(value: &Value) -> Value {
    let text = value
        .as_str()
        .map_or_else(|| value.to_string(), str::to_owned);
    json!({"bytes": text.len(), "sha256": sha256_hex(text.as_bytes())})
}

fn cut(mut text: String) -> String {
    if text.len() > MAX_TEXT {
        let end = (0..=MAX_TEXT)
            .rev()
            .find(|i| text.is_char_boundary(*i))
            .unwrap_or(0);
        text.truncate(end);
        text.push('…');
    }
    text
}

/// The redacted form of `args` as JSON text of at most 4096 bytes. `schema` is the tool's input schema.
pub(crate) fn inputs(schema: &Map<String, Value>, args: &Map<String, Value>) -> String {
    let mut out = Map::new();
    for (name, value) in args {
        let Some(field) = schema.get("properties").and_then(|p| p.get(name)) else {
            continue;
        };
        let typed = match field.get("type").and_then(Value::as_str) {
            Some("string") => value.is_string(),
            Some("integer" | "number") => value.is_number(),
            Some("boolean") => value.is_boolean(),
            _ => false,
        };
        let content = field.get("x-content") == Some(&Value::Bool(true));
        let kept = match value.as_str() {
            Some(text) if typed && name == "sql" => Value::String(cut(sql(text))),
            Some(text) if typed && !content => Value::String(cut(text.to_owned())),
            _ if typed && !content => value.clone(),
            _ => hashed(value),
        };
        out.insert(name.clone(), kept);
    }
    let whole = Value::Object(out);
    let text = whole.to_string();
    if text.len() <= MAX_BYTES {
        text
    } else {
        json!({"truncated": hashed(&whole)}).to_string()
    }
}

/// `text` with string and number literals as `?` and comments dropped. A double-quoted text is a string in Spark's
/// default dialect, so it goes too; a backquoted identifier stays. An unclosed quote or comment hides the rest.
fn sql(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    // The last character was part of a word, so a digit after it is part of that word (`t1`).
    let mut in_word = false;
    while let Some(c) = chars.next() {
        match c {
            '\'' | '"' => {
                // Whether Spark's lexer ends a name at a letter outside ASCII is not settled here, and it decides
                // where a raw string's quotes are, so the rest is hidden.
                if out.strip_suffix(['r', 'R']).is_some_and(|before| {
                    before.ends_with(|b: char| !b.is_ascii() && !b.is_whitespace())
                }) {
                    out.push('?');
                    break;
                }
                // `r'..'` takes no escapes; the `r` is a word of its own, not the end of a name.
                let raw = out.strip_suffix(['r', 'R']).is_some_and(|before| {
                    in_word && !before.ends_with(|b: char| b.is_alphanumeric() || b == '_')
                });
                while let Some(next) = chars.next() {
                    if next == '\\' && !raw {
                        chars.next();
                    } else if next == c && chars.next_if_eq(&c).is_none() {
                        break;
                    }
                }
                out.push('?');
                in_word = false;
            }
            '`' => {
                out.push(c);
                for next in chars.by_ref() {
                    out.push(next);
                    if next == '`' {
                        break;
                    }
                }
                in_word = false;
            }
            '-' if chars.peek() == Some(&'-') => {
                // As Spark's lexer: a backslash before the newline carries the comment on.
                let mut last = ' ';
                for next in chars.by_ref() {
                    if next == '\r' || (next == '\n' && last != '\\') {
                        out.push('\n');
                        break;
                    }
                    last = next;
                }
                in_word = false;
            }
            '/' if chars.peek() == Some(&'*') => {
                chars.next();
                // Spark's bracketed comments nest.
                let mut depth = 1u32;
                while depth > 0
                    && let Some(next) = chars.next()
                {
                    if next == '*' && chars.next_if_eq(&'/').is_some() {
                        depth -= 1;
                    } else if next == '/' && chars.next_if_eq(&'*').is_some() {
                        depth += 1;
                    }
                }
                out.push(' ');
                in_word = false;
            }
            d if d.is_ascii_digit() && !in_word => {
                while chars
                    .next_if(|n| n.is_ascii_alphanumeric() || *n == '.' || *n == '_')
                    .is_some()
                {}
                out.push('?');
            }
            other => {
                in_word = other.is_alphanumeric() || other == '_';
                out.push(other);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn object(value: Value) -> Map<String, Value> {
        match value {
            Value::Object(map) => map,
            _ => Map::new(),
        }
    }

    #[test]
    fn literals_and_comments_leave_the_sql() {
        for (text, kept) in [
            (
                "SELECT * FROM t1 WHERE a = 'x''y\\'z' AND b = 12.5e3",
                "SELECT * FROM t1 WHERE a = ? AND b = ?",
            ),
            (
                "select \"v\", r'a\\', `c 1` from x",
                "select ?, r?, `c 1` from x",
            ),
            ("a -- marker\n/* marker * / */b", "a \n b"),
            ("x = 'marker", "x = ?"),
            ("x /* marker", "x  "),
            ("a /* one /* two */ marker */ b", "a   b"),
            ("a /* /* */ marker", "a  "),
            ("a -- x\\\nmarker's\nb", "a \nb"),
            ("a -- x\rb", "a \nb"),
            ("ér'a\\' x 'marker'", "ér?"),
            // The second `'` closes: after a name that ends in `r`, a backslash still escapes.
            ("bar'a\\' marker' x", "bar? x"),
        ] {
            assert_eq!(sql(text), kept, "{text}");
        }
    }

    #[test]
    fn fields_are_recorded_by_the_schema() {
        let schema = object(json!({"properties": {
            "sql": {"type": "string", "x-content": true},
            "query": {"type": "string", "x-content": true},
            "name": {"type": "string"},
            "max_rows": {"type": "integer"},
        }}));
        let args = json!({"sql": "SELECT 'marker'", "query": "marker", "name": "sales",
            "max_rows": {"marker": 1}, "other": "marker"});
        let text = inputs(&schema, &object(args));
        assert!(!text.contains("marker"), "{text}");
        assert!(
            text.contains("\"sql\":\"SELECT ?\"") && text.contains("sales"),
            "{text}"
        );
        assert!(text.contains(&sha256_hex(b"marker")), "{text}");
    }

    #[test]
    fn the_text_fits_the_column() {
        let schema =
            object(json!({"properties": {"a": {"type": "string"}, "b": {"type": "string"}}}));
        let long = "é".repeat(5000);
        let one = json!({"a": long});
        let text = inputs(&schema, &object(one));
        assert!(
            text.len() <= MAX_BYTES && text.contains('…'),
            "{}",
            text.len()
        );
        let two = json!({"a": long, "b": long});
        let text = inputs(&schema, &object(two));
        // The first key, just past the opening brace.
        assert_eq!(text.find("\"truncated\""), Some(1), "{text}");
    }
}
