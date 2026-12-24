// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Whether a stored text is one query and nothing else, so that it may be put behind a prefix such as `EXPLAIN`.
//!
//! The engine's own answer for the whole text comes too late for that: `EXPLAIN SELECT 1; DROP TABLE t` begins well.
//! This is no parser. It knows words, strings, comments and parentheses, and refuses what it is not sure of: a query
//! refused here has no plan, while a command let through would reach the engine. So it refuses the few forms that the
//! engine's lexer may end elsewhere (dollar quotes, a hint with a string, a hint inside a comment, a path without
//! quotes) and `${name}`, which the engine replaces before it reads the text. What it lets through may still be wrong
//! SQL, such as a `WITH` list with a word too many; the engine refuses that itself.

use super::definite::after_comment;

/// What matters of a text: its words, and every other character outside strings, names in quotes and comments.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Token<'a> {
    Word(&'a str),
    /// A string or a name in quotes.
    Quoted,
    Mark(char),
}

impl Token<'_> {
    fn is(self, word: &str) -> bool {
        matches!(self, Token::Word(w) if w.eq_ignore_ascii_case(word))
    }

    fn is_any(self, words: &[&str]) -> bool {
        words.iter().any(|word| self.is(word))
    }
}

/// A string or a comment without an end, or with an end that is not certain.
struct Unclear;

/// The words that a query begins with, `WITH` and an opening parenthesis apart.
const QUERY: [&str; 4] = ["SELECT", "VALUES", "TABLE", "FROM"];

/// The words that may follow the parentheses of a `WITH` list, `AS` and the start of a query apart: a set operation
/// or the end of a query in parentheses.
const AFTER_QUERY: [&str; 6] = ["UNION", "INTERSECT", "EXCEPT", "MINUS", "ORDER", "LIMIT"];

/// Where in the text the reading is.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Part {
    Start,
    /// In the list of `WITH`, before the query itself.
    With,
    /// In the query. `from`: it began with `FROM`, which may also begin an insert of many targets.
    Body {
        from: bool,
    },
    /// After the `;` at the end.
    Ended,
}

/// Whether `sql` is one query, with at most a `;` after it. `false` for a command, for several statements, and for a
/// text that ends inside a string, a comment or parentheses. A second `;` is refused too, though it adds no statement.
#[must_use]
pub fn is_one_query(sql: &str) -> bool {
    !sql.contains("${") && one_query(sql).unwrap_or(false)
}

fn one_query(sql: &str) -> Result<bool, Unclear> {
    let mut part = Part::Start;
    let mut depth = 0_u32;
    // The token before. Where the depth is 0, a `)` here is the end of a group at that depth.
    let mut last = None;
    let mut rest = sql;
    while let Some((token, after)) = next(rest)? {
        rest = after;
        let closed = last == Some(Token::Mark(')'));
        match token {
            Token::Mark('(') => {
                depth += 1;
                if part == Part::Start {
                    continue;
                }
            }
            Token::Mark(')') => {
                let Some(outer) = depth.checked_sub(1) else {
                    return Ok(false);
                };
                depth = outer;
            }
            Token::Mark(';') => {
                let whole = depth == 0
                    && (matches!(part, Part::Body { .. }) || part == Part::With && closed);
                if !whole {
                    return Ok(false);
                }
                part = Part::Ended;
                last = None;
                continue;
            }
            _ => {}
        }
        match part {
            Part::Start if token.is("WITH") && depth == 0 => part = Part::With,
            Part::Start if token.is("WITH") => part = Part::Body { from: false },
            Part::Start if token.is_any(&QUERY) => {
                part = Part::Body {
                    from: token.is("FROM"),
                };
            }
            Part::Start | Part::Ended => return Ok(false),
            Part::With if depth == 0 && closed => {
                if token.is_any(&QUERY) || token.is_any(&AFTER_QUERY) {
                    part = Part::Body {
                        from: token.is("FROM"),
                    };
                } else if !(matches!(token, Token::Mark(',' | ')')) || token.is_any(&["AS", "MAX"]))
                {
                    return Ok(false);
                }
            }
            Part::Body { from: true } if depth == 0 && token.is("INSERT") => {
                if let Some((into, _)) = next(rest)?
                    && into.is_any(&["INTO", "OVERWRITE"])
                {
                    return Ok(false);
                }
            }
            Part::With | Part::Body { .. } => {}
        }
        last = Some(token);
    }
    Ok(depth == 0
        && match part {
            Part::Body { .. } | Part::Ended => true,
            Part::With => last == Some(Token::Mark(')')),
            Part::Start => false,
        })
}

/// The next token and the text after it; `None` at the end.
fn next(sql: &str) -> Result<Option<(Token<'_>, &str)>, Unclear> {
    let mut rest = sql;
    loop {
        rest = rest.trim_start();
        if let Some(line) = rest.strip_prefix("--") {
            let (comment, after) = line.split_at(line.find(['\n', '\r']).unwrap_or(line.len()));
            // A `\` before the line's end carries the comment on to the next line in some versions.
            if comment.ends_with('\\') {
                return Err(Unclear);
            }
            rest = after;
        } else if rest.starts_with("*/") {
            // The engine reads `*/*` as the end of a hint and a `*`, not as a `*` and a comment.
            return Err(Unclear);
        } else if rest.starts_with("/*") {
            rest = after_block(rest)?;
        } else {
            break;
        }
    }
    let Some(first) = rest.chars().next() else {
        return Ok(None);
    };
    let in_word = |c: char| c.is_alphanumeric() || c == '_';
    if matches!(first, '\'' | '"' | '`') {
        return Ok(Some((Token::Quoted, after_quoted(rest, first != '`')?)));
    }
    if in_word(first) {
        let (word, after) = rest.split_at(rest.find(|c| !in_word(c)).unwrap_or(rest.len()));
        if word.eq_ignore_ascii_case("r") && after.starts_with(['\'', '"']) {
            return Ok(Some((Token::Quoted, after_quoted(after, false)?)));
        }
        // `1e+5r'\'` is a number and a raw string; `file://b/*` is one name.
        let glued = word.ends_with(['r', 'R']) && after.starts_with(['\'', '"']);
        if glued || after.starts_with("://") {
            return Err(Unclear);
        }
        return Ok(Some((Token::Word(word), after)));
    }
    if first == '$' {
        return Err(Unclear);
    }
    let after = rest.get(first.len_utf8()..).unwrap_or_default();
    Ok(Some((Token::Mark(first), after)))
}

/// The text after the comment or the hint that `text` begins with. The engine reads the inside of a hint as SQL, where a
/// string may hold the `*/`; and a `/*+` inside a comment opens nothing there, so that the comment ends earlier.
fn after_block(text: &str) -> Result<&str, Unclear> {
    if let Some(hint) = text.strip_prefix("/*+") {
        let (inside, after) = hint.split_once("*/").ok_or(Unclear)?;
        let unsure = inside.contains(['\'', '"', '`', '$', ';'])
            || ["--", "/*", "://"].iter().any(|mark| inside.contains(mark));
        return if unsure { Err(Unclear) } else { Ok(after) };
    }
    let after = after_comment(text).ok_or(Unclear)?;
    let comment = text.strip_suffix(after).ok_or(Unclear)?;
    if comment.contains("/*+") {
        return Err(Unclear);
    }
    Ok(after)
}

/// The text after the string that `text` begins with. `escapes`: a `\` takes the character after it along. A doubled
/// quote reads as the end and the start of another string, which covers the same text.
fn after_quoted(text: &str, escapes: bool) -> Result<&str, Unclear> {
    let mut chars = text.chars();
    let quote = chars.next().ok_or(Unclear)?;
    while let Some(c) = chars.next() {
        if c == quote {
            return Ok(chars.as_str());
        }
        if escapes && c == '\\' {
            chars.next();
        }
    }
    Err(Unclear)
}

#[cfg(test)]
mod tests {
    use super::is_one_query;

    #[test]
    fn a_query_is_taken() {
        for sql in [
            "SELECT 1",
            "  select a from t ;  ",
            "SELECT 1; -- done\n /* really */",
            "-- first\nSELECT 1",
            "/* a /* nested */ b */ VALUES (1), (2)",
            "SELECT /*+ BROADCAST(t), REPARTITION(3) */ a FROM t",
            "SELECT '$1', '/*+', 's3://b/k' FROM t -- it's /*+",
            "TABLE t",
            "FROM t SELECT a",
            "FROM t |> WHERE a > 1",
            "FROM (SELECT insert FROM t) SELECT insert",
            "(SELECT 1) UNION (SELECT 2)",
            "((SELECT 1))",
            "(WITH x AS (SELECT 1) SELECT * FROM x) LIMIT 1",
            "SELECT ';', \"; DROP\", `;`, 'it''s;', 'a\\';b' FROM t",
            "SELECT r'\\', R\"\\\" FROM t",
            "SELECT 1 /* ; */ -- ;\n + 1",
            "SELECT 1 -- a comment\r\n",
            "SELECT insert, delete FROM t",
            "SELECT 'é;' AS é",
            "WITH x AS (SELECT 1) SELECT * FROM x",
            "WITH x AS (SELECT 1), y (a, b) AS (SELECT 1, 2) FROM y SELECT a",
            "WITH RECURSIVE x (n) MAX RECURSION LEVEL 5 AS (SELECT 1) TABLE x",
            "WITH x AS (SELECT 1) (SELECT * FROM x) LIMIT 1;",
            "WITH x AS (SELECT 1) (SELECT * FROM x)",
            "WITH x AS ((SELECT 1)) SELECT * FROM x",
            "WITH select AS (SELECT 1) SELECT * FROM select",
        ] {
            assert!(is_one_query(sql), "{sql}");
        }
    }

    #[test]
    fn anything_else_is_refused() {
        for sql in [
            "",
            " -- nothing\n",
            ";",
            "; SELECT 1",
            "DROP TABLE t",
            "INSERT INTO t SELECT 1",
            "EXPLAIN SELECT 1",
            "'SELECT 1'",
            "SELECT 1; DROP TABLE t",
            "SELECT 1;;",
            "SELECT r'\\' ; DROP TABLE t --'",
            "SELECT (1; DROP TABLE t)",
            "SELECT 1)",
            "SELECT (1",
            "SELECT 'open",
            "SELECT 'open\\'",
            "SELECT `open",
            "SELECT 1 /* open",
            "SELECT 1 */* ; DROP TABLE t */",
            "(DROP TABLE t)",
            "((INSERT INTO t SELECT 1))",
            "()",
            "SELECT 1 -- goes on \\\n; DROP TABLE t",
            "SELECT 1 /* a /*+ b */ ; DROP TABLE t -- */",
            "SELECT /*+ a(' */ 1, ') */ 1 ; DROP TABLE t --'",
            "SELECT /*+ a -- */ 1, '\n */ 1 ; DROP TABLE t --'",
            "SELECT /*+ open",
            "SELECT $$ ' $$ ; DROP TABLE t --'",
            "SELECT $a$ ' $a$ ; DROP TABLE t --'",
            "SELECT 1e+5r'\\' ; DROP TABLE t --'",
            "SELECT * FROM file://b/*' ; DROP TABLE t -- */ '",
            "SELECT 1 ${x}",
            "SELECT '${x}'",
            "WITH x AS (SELECT 1) INSERT INTO t SELECT * FROM x",
            "WITH x AS (SELECT 1) DELETE FROM t",
            "WITH x AS (SELECT 1) MERGE INTO t USING x ON true WHEN MATCHED THEN DELETE",
            "WITH x AS (SELECT 1); DROP TABLE t",
            "WITH x AS",
            "WITH x; SELECT 1",
            "WITH x AS (SELECT 1) FROM x INSERT INTO t SELECT *",
            "FROM s INSERT INTO t SELECT a INSERT INTO u SELECT a",
            "FROM s insert /* now */ overwrite TABLE t SELECT a",
        ] {
            assert!(!is_one_query(sql), "{sql}");
        }
    }
}
