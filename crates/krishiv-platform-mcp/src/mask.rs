// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Literals of the SQL a context tool answers, hidden from a caller whose workspace keeps row values back.
//!
//! This is not a SQL parser. It hides every quoted string (a double-quoted name too), every number and every comment.
//! Where it cannot tell where a literal ends (a backslash, a `$`, an unclosed quote, name or comment) it hides the
//! whole statement, because the SQL of a verified query is stored as written and dialects read those differently.

use serde_json::Value;

/// Replaces the literals of every `sql` string in `value` with `?`: a context answer names a statement's SQL so.
pub(crate) fn mask_verified_queries(value: &mut Value) {
    match value {
        Value::Object(map) => {
            if let Some(Value::String(sql)) = map.get_mut("sql") {
                *sql = mask_literals(sql);
            }
            map.values_mut().for_each(mask_verified_queries);
        }
        Value::Array(items) => items.iter_mut().for_each(mask_verified_queries),
        _ => {}
    }
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn mask_literals(sql: &str) -> String {
    try_mask(sql).unwrap_or_else(|| "?".to_owned())
}

/// `None` when the end of a literal is in doubt.
fn try_mask(sql: &str) -> Option<String> {
    if sql.contains('\\') || sql.contains('$') {
        return None;
    }
    let mut out = String::with_capacity(sql.len());
    let mut chars = sql.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\'' | '"' => {
                loop {
                    if chars.next()? == c && chars.next_if_eq(&c).is_none() {
                        break;
                    }
                }
                out.push('?');
            }
            '`' => {
                out.push(c);
                loop {
                    let inner = chars.next()?;
                    out.push(inner);
                    if inner == c {
                        match chars.next_if_eq(&c) {
                            Some(doubled) => out.push(doubled),
                            None => break,
                        }
                    }
                }
            }
            '-' if chars.next_if_eq(&'-').is_some() => {
                while chars
                    .next_if(|&next| !matches!(next, '\n' | '\r'))
                    .is_some()
                {}
                out.push(' ');
            }
            '/' if chars.next_if_eq(&'*').is_some() => {
                let mut depth = 1_usize;
                while depth > 0 {
                    match chars.next()? {
                        '*' if chars.next_if_eq(&'/').is_some() => depth -= 1,
                        '/' if chars.next_if_eq(&'*').is_some() => depth += 1,
                        _ => {}
                    }
                }
                out.push(' ');
            }
            c if c.is_ascii_digit()
                || (c == '.' && chars.peek().is_some_and(char::is_ascii_digit)) =>
            {
                let mut last = c;
                while let Some(next) = chars.next_if(|&next| {
                    is_word(next)
                        || next == '.'
                        || (matches!(next, '+' | '-') && matches!(last, 'e' | 'E'))
                }) {
                    last = next;
                }
                out.push('?');
            }
            c if is_word(c) => {
                out.push(c);
                while let Some(next) = chars.next_if(|&next| is_word(next)) {
                    out.push(next);
                }
            }
            other => out.push(other),
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::{mask_literals, mask_verified_queries};
    use serde_json::json;

    #[test]
    fn strings_numbers_and_comments_are_hidden() {
        for (sql, masked) in [
            (
                "SELECT a1 FROM t2 WHERE n = 'Ann' AND v > 10.5e-3",
                "SELECT a1 FROM t2 WHERE n = ? AND v > ?",
            ),
            ("SELECT 'o''k', x", "SELECT ?, x"),
            (
                r#"SELECT "Ann", `a ``1` FROM t"#,
                "SELECT ?, `a ``1` FROM t",
            ),
            (
                "SELECT 1 -- Ann\n, .5 /* a /* 2 */ b */ FROM t",
                "SELECT ?  \n, ?   FROM t",
            ),
            ("SELECT X'0A', DATE '2020-01-01'", "SELECT X?, DATE ?"),
            ("SELECT a - b / c", "SELECT a - b / c"),
            ("SELECT 1 -- x\r, 'abc\nAnn'", "SELECT ?  \r, ?"),
            // The end of a literal is in doubt: nothing of the statement is shown.
            (r"SELECT r'x''\'' AS c, 'Ann'", "?"),
            ("SELECT 1 -- note \\\nit's\n, 'Ann'", "?"),
            (r"SELECT 'C:\' AS p, 'Ann'", "?"),
            ("SELECT $$Ann$$", "?"),
            ("SELECT $a$Ann$a$", "?"),
            ("SELECT 'Ann', 'open", "?"),
            ("SELECT `x, 'Ann', 42 FROM t", "?"),
            ("SELECT 1 /* Ann", "?"),
        ] {
            assert_eq!(mask_literals(sql), masked, "{sql}");
        }
    }

    #[test]
    fn only_sql_strings_change() {
        let mut answer = json!({ "items": [
            { "question": "Which orders of 2024?", "sql": "SELECT 1", "id": "a" },
            { "name": "churn", "definition": "no order in 90 days" },
            { "sql": "SELECT 'Ann'" },
        ]});
        mask_verified_queries(&mut answer);
        assert_eq!(answer["items"][0]["sql"], "SELECT ?");
        assert_eq!(answer["items"][0]["question"], "Which orders of 2024?");
        assert_eq!(answer["items"][1]["definition"], "no order in 90 days");
        assert_eq!(answer["items"][2]["sql"], "SELECT ?");
    }
}
