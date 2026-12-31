// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The literals of an SQL text, hidden from a reader who may not see row values.
//!
//! This is not a SQL parser. It hides every quoted string (a double-quoted name too), every number, `TRUE` and `FALSE`,
//! and every comment. Where it cannot tell where a literal ends (a backslash, a `$`, an unclosed quote, name or comment)
//! it hides the whole text, because it is as its author wrote it, perhaps cut short, and dialects read those
//! differently: so also for a hint (`/*+`), which some lexers end at the first `*/` even inside a string, and for a `*/`
//! that ends no comment. It also hides the whole text when a statement in it takes a value without quotes
//! (`SET key=value`, `ADD JAR path`, a URL), as such a value has no form to know it by.
//!
//! A backquoted name is shown when it can only be a name. One with any other character than letters, digits, `_`, `-`,
//! `.`, a space or a doubled backquote can be a path with a password in it, so it is shown as `` `?` ``.

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// `sql` with each of its literals as `?` ([the module](self)).
#[must_use]
pub fn mask_literals(sql: &str) -> String {
    try_mask(sql).unwrap_or_else(|| "?".to_owned())
}

/// The words before a statement that `EXPLAIN` explains.
const EXPLAIN: [&str; 6] = [
    "EXPLAIN",
    "EXTENDED",
    "FORMATTED",
    "CODEGEN",
    "COST",
    "ANALYZE",
];

/// The statements that take a value without quotes, and the script that can hold them.
const RAW: [&str; 7] = ["SET", "RESET", "ADD", "LIST", "REFRESH", "SOURCE", "BEGIN"];

/// The statements in which `SET` assigns an expression or a property, whose literals have a form.
const ASSIGNS: [&str; 3] = ["UPDATE", "MERGE", "ALTER"];

fn is_one(word: &str, of: &[&str]) -> bool {
    of.iter().any(|one| one.eq_ignore_ascii_case(word))
}

/// `None` when the end of a literal is in doubt, or a value may have no quotes.
fn try_mask(sql: &str) -> Option<String> {
    if sql.contains('\\') || sql.contains('$') {
        return None;
    }
    let mut out = String::with_capacity(sql.len());
    let mut chars = sql.chars().peekable();
    // The first word of the statement, but for `EXPLAIN`: whether `SET` assigns in it.
    let mut assigns: Option<bool> = None;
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
                let mut name = String::new();
                let mut plain = true;
                loop {
                    let inner = chars.next()?;
                    if inner == c {
                        if chars.next_if_eq(&c).is_none() {
                            break;
                        }
                        name.push(c);
                    } else {
                        plain &= is_word(inner) || matches!(inner, '-' | '.' | ' ');
                    }
                    name.push(inner);
                }
                out.push(c);
                out.push_str(if plain { &name } else { "?" });
                out.push(c);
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
                    // A hint, here or inside the comment.
                    if chars.peek() == Some(&'+') {
                        return None;
                    }
                    loop {
                        match chars.next()? {
                            '*' if chars.next_if_eq(&'/').is_some() => {
                                depth -= 1;
                                break;
                            }
                            '/' if chars.next_if_eq(&'*').is_some() => {
                                depth += 1;
                                break;
                            }
                            _ => {}
                        }
                    }
                }
                out.push(' ');
            }
            '*' if chars.peek() == Some(&'/') => return None,
            ':' if chars.peek() == Some(&'/') => return None,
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
                let mut word = String::from(c);
                while let Some(next) = chars.next_if(|&next| is_word(next)) {
                    word.push(next);
                }
                match assigns {
                    None if is_one(&word, &RAW) => return None,
                    None if !is_one(&word, &EXPLAIN) => assigns = Some(is_one(&word, &ASSIGNS)),
                    Some(false) if word.eq_ignore_ascii_case("SET") => return None,
                    _ => {}
                }
                if is_one(&word, &["TRUE", "FALSE"]) {
                    out.push('?');
                } else {
                    out.push_str(&word);
                }
            }
            ';' => {
                assigns = None;
                out.push(c);
            }
            other => out.push(other),
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::mask_literals;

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
            (
                "SELECT true, a IS NOT False, trued FROM t",
                "SELECT ?, a IS NOT ?, trued FROM t",
            ),
        ] {
            assert_eq!(mask_literals(sql), masked, "{sql}");
        }
    }

    #[test]
    fn a_text_whose_comments_end_in_doubt_is_hidden() {
        for sql in [
            "SELECT /*+ H('*/') */ 'private' -- '",
            "SELECT /*+ BROADCAST(t) */ a FROM t",
            "SELECT /* a /*+ H('*/') */ */ 'private' -- '",
            "SELECT 1 */ 'private'",
        ] {
            assert_eq!(mask_literals(sql), "?", "{sql}");
        }
        for (sql, masked) in [
            ("SELECT /* + */ a", "SELECT   a"),
            ("SELECT /* a */+1", "SELECT  +?"),
            ("SELECT '/*+ */' || a", "SELECT ? || a"),
            ("SELECT a * b", "SELECT a * b"),
        ] {
            assert_eq!(mask_literals(sql), masked, "{sql}");
        }
    }

    #[test]
    fn a_path_is_hidden() {
        for (sql, masked) in [
            (
                "SELECT * FROM parquet.`s3://user:password@bucket/data`",
                "SELECT * FROM parquet.`?`",
            ),
            (
                "SELECT * FROM csv.`/data/ann/a.csv` c",
                "SELECT * FROM csv.`?` c",
            ),
            ("SELECT `a ``/ b`, `b`", "SELECT `?`, `b`"),
            (
                "SELECT * FROM `my-data`.`t 1.x`",
                "SELECT * FROM `my-data`.`t 1.x`",
            ),
            ("SELECT * FROM s3://user:password@bucket/data", "?"),
            ("SELECT a:b, c::int FROM t", "SELECT a:b, c::int FROM t"),
        ] {
            assert_eq!(mask_literals(sql), masked, "{sql}");
        }
    }

    #[test]
    fn a_statement_with_a_value_without_quotes_is_hidden() {
        for sql in [
            "SET fs.s3a.secret.key=abc123",
            " /* x */ set\n k = abc",
            "SELECT 1; SET k=abc",
            "UPDATE t SET a = 1; SET k=abc",
            "BEGIN SET k = abc; END",
            "IF a THEN SET k = abc",
            "(SET k=abc)",
            "ADD JAR s3://key:secret@bucket/a.jar",
            "EXPLAIN EXTENDED REFRESH s3://key:secret@bucket/a",
            "RESET k",
        ] {
            assert_eq!(mask_literals(sql), "?", "{sql}");
        }
        for (sql, masked) in [
            ("UPDATE t SET a = 1, b = 'x'", "UPDATE t SET a = ?, b = ?"),
            (
                "EXPLAIN MERGE INTO t USING s ON t.a = s.a WHEN MATCHED THEN UPDATE SET b = true",
                "EXPLAIN MERGE INTO t USING s ON t.a = s.a WHEN MATCHED THEN UPDATE SET b = ?",
            ),
            (
                "alter table t set tblproperties ('k' = 'abc');",
                "alter table t set tblproperties (? = ?);",
            ),
        ] {
            assert_eq!(mask_literals(sql), masked, "{sql}");
        }
    }
}
