// SPDX-License-Identifier: AGPL-3.0-only

//! Literals of the SQL a context tool answers, hidden from a caller whose workspace keeps row values back.
//!
//! This is not a SQL parser. Where it cannot tell, it hides more: every quoted string (a double-quoted name too),
//! every number, and every comment.

use serde_json::Value;

/// Replaces the literals of every verified query in `value` with `?`.
pub(crate) fn mask_verified_queries(value: &mut Value) {
    match value {
        Value::Object(map) => {
            if map.contains_key("question")
                && let Some(Value::String(sql)) = map.get_mut("sql")
            {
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
    let mut out = String::with_capacity(sql.len());
    let mut chars = sql.chars().peekable();
    // The word that ends right before the current character: `r'...'` has no escapes.
    let mut raw = false;
    while let Some(c) = chars.next() {
        let after_raw_prefix = std::mem::take(&mut raw);
        match c {
            '\'' | '"' => {
                while let Some(inner) = chars.next() {
                    if inner == '\\' && !after_raw_prefix {
                        chars.next();
                    } else if inner == c && chars.next_if_eq(&c).is_none() {
                        break;
                    }
                }
                out.push('?');
            }
            '`' => {
                out.push(c);
                while let Some(inner) = chars.next() {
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
                while chars.next_if(|&next| next != '\n').is_some() {}
                out.push(' ');
            }
            '/' if chars.next_if_eq(&'*').is_some() => {
                let mut depth = 1_usize;
                while depth > 0 {
                    match chars.next() {
                        Some('*') if chars.next_if_eq(&'/').is_some() => depth -= 1,
                        Some('/') if chars.next_if_eq(&'*').is_some() => depth += 1,
                        Some(_) => {}
                        None => break,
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
                let start = out.len();
                out.push(c);
                while let Some(next) = chars.next_if(|&next| is_word(next)) {
                    out.push(next);
                }
                raw = out
                    .get(start..)
                    .is_some_and(|word| word.eq_ignore_ascii_case("r"));
            }
            other => out.push(other),
        }
    }
    out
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
            (r"SELECT 'it\'s', 'o''k', x", "SELECT ?, ?, x"),
            (r"SELECT r'a\', 'b'", "SELECT r?, ?"),
            (
                r#"SELECT "Ann", `a ``1` FROM t"#,
                "SELECT ?, `a ``1` FROM t",
            ),
            (
                "SELECT 1 -- Ann\n, .5 /* a /* 2 */ b */ FROM t",
                "SELECT ?  \n, ?   FROM t",
            ),
            ("SELECT X'0A', DATE '2020-01-01'", "SELECT X?, DATE ?"),
            ("SELECT a - b / c, 'open", "SELECT a - b / c, ?"),
        ] {
            assert_eq!(mask_literals(sql), masked, "{sql}");
        }
    }

    #[test]
    fn only_the_sql_of_a_verified_query_changes() {
        let mut answer = json!({ "items": [
            { "question": "Which orders of 2024?", "sql": "SELECT 1", "id": "a" },
            { "name": "churn", "definition": "no order in 90 days" },
        ]});
        mask_verified_queries(&mut answer);
        assert_eq!(answer["items"][0]["sql"], "SELECT ?");
        assert_eq!(answer["items"][0]["question"], "Which orders of 2024?");
        assert_eq!(answer["items"][1]["definition"], "no order in 90 days");
    }
}
