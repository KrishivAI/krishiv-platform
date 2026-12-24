// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The SQL a tag policy may hold (design `platform-id2-governed-tags.md` section 4.1 rule 5).
//!
//! [`check`] reads an expression as one Spark SQL scalar expression over the row's columns and refuses everything
//! else, so a refused form is one this module does not know rather than one it knows to be bad: a function is
//! allowed by name from a list of deterministic built-in scalar functions, so an aggregate, a window or table
//! function, a UDF and `rand()` are refused, and there is no syntax for a subquery, `OVER`, a parameter or a second
//! statement. The engine checks the expression again when it plans the statement.
//!
//! An expression is put inside another (a filter in parentheses beside others), so its text must end where this
//! module thinks it does. Forms that Spark reads in more than one way, by its version or its settings, are refused:
//! comments, double quotes (a string or a name) and a prefixed string (`r'…'`, where a backslash is no escape).
//!
//! [`specialize`] writes the expression for one column and one principal: `col` becomes the masked column and
//! `:groups` the principal's team names.

use std::fmt;

/// The longest expression, in characters.
pub const MAX_LENGTH: usize = 4_000;
/// How deep parentheses, calls and prefix operators may nest.
const MAX_DEPTH: usize = 32;

/// What an expression is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// The value shown in place of a column's, which it names `col`.
    Mask,
    /// Whether a row is shown.
    RowFilter,
}

/// Why an expression is refused, and where.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Problem {
    /// The character it was found at, from 1.
    pub at: usize,
    /// What is wrong, as the end of a sentence.
    pub why: String,
}

impl fmt::Display for Problem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "at character {}: {}", self.at, self.why)
    }
}

/// The deterministic built-in scalar functions a policy may call, sorted.
const FUNCTIONS: &[&str] = &[
    "abs",
    "array",
    "array_contains",
    "array_join",
    "arrays_overlap",
    "ascii",
    "base64",
    "bigint",
    "bin",
    "boolean",
    "btrim",
    "ceil",
    "ceiling",
    "char_length",
    "character_length",
    "coalesce",
    "concat",
    "concat_ws",
    "contains",
    "crc32",
    "date",
    "date_add",
    "date_format",
    "date_sub",
    "date_trunc",
    "datediff",
    "day",
    "dayofmonth",
    "dayofweek",
    "dayofyear",
    "decimal",
    "double",
    "element_at",
    "elt",
    "endswith",
    "float",
    "floor",
    "from_utc_timestamp",
    "get_json_object",
    "greatest",
    "hash",
    "hex",
    "hour",
    "if",
    "ifnull",
    "initcap",
    "instr",
    "int",
    "isnotnull",
    "isnull",
    "last_day",
    "lcase",
    "least",
    "left",
    "length",
    "levenshtein",
    "locate",
    "lower",
    "lpad",
    "ltrim",
    "make_date",
    "map_keys",
    "map_values",
    "mask",
    "md5",
    "minute",
    "mod",
    "month",
    "months_between",
    "named_struct",
    "nullif",
    "nvl",
    "nvl2",
    "octet_length",
    "overlay",
    "pmod",
    "quarter",
    "regexp_extract",
    "regexp_like",
    "regexp_replace",
    "repeat",
    "replace",
    "reverse",
    "right",
    "rlike",
    "round",
    "rpad",
    "rtrim",
    "second",
    "sha",
    "sha1",
    "sha2",
    "sign",
    "signum",
    "size",
    "smallint",
    "soundex",
    "split",
    "split_part",
    "startswith",
    "string",
    "struct",
    "substr",
    "substring",
    "substring_index",
    "timestamp",
    "tinyint",
    "to_date",
    "to_timestamp",
    "to_utc_timestamp",
    "translate",
    "trim",
    "trunc",
    "ucase",
    "unbase64",
    "unhex",
    "upper",
    "weekday",
    "weekofyear",
    "xxhash64",
    "year",
];

/// Names that are a function without parentheses when the table has no such column.
const BARE_FUNCTIONS: &[&str] = &[
    "current_catalog",
    "current_database",
    "current_date",
    "current_schema",
    "current_time",
    "current_timestamp",
    "current_user",
    "localtime",
    "localtimestamp",
    "now",
    "session_user",
    "user",
];

/// Words that are no column name here; as a column, they are written in backquotes.
const RESERVED: &[&str] = &[
    "and", "as", "between", "case", "cast", "distinct", "else", "end", "false", "from", "in",
    "interval", "is", "like", "ilike", "lateral", "not", "null", "or", "over", "rlike", "select",
    "table", "then", "true", "try_cast", "union", "values", "when", "where", "with",
];

/// The types `CAST` may name.
const TYPES: &[&str] = &[
    "bigint",
    "binary",
    "boolean",
    "byte",
    "date",
    "dec",
    "decimal",
    "double",
    "float",
    "int",
    "integer",
    "long",
    "numeric",
    "real",
    "short",
    "smallint",
    "string",
    "timestamp",
    "timestamp_ltz",
    "timestamp_ntz",
    "tinyint",
];

#[derive(Debug, Clone, PartialEq, Eq)]
enum Token {
    /// A plain word, in lower case.
    Word(String),
    /// A name in backquotes.
    Quoted,
    Number,
    Text,
    /// `:groups`.
    Groups,
    Symbol(&'static str),
}

/// A token and its bytes in the expression.
#[derive(Debug, Clone)]
struct Lexeme {
    token: Token,
    start: usize,
    end: usize,
}

const SYMBOLS: &[&str] = &[
    "<=>", "<=", ">=", "<>", "!=", "==", "||", "(", ")", "[", "]", ",", ".", "+", "-", "*", "/",
    "%", "=", "<", ">", "!", "&", "|", "^", "~",
];

fn problem(text: &str, byte: usize, why: impl Into<String>) -> Problem {
    let before = text.get(..byte).unwrap_or(text);
    Problem {
        at: before.chars().count() + 1,
        why: why.into(),
    }
}

fn is_word_start(c: char) -> bool {
    c.is_ascii_alphabetic() || c == '_'
}

fn is_word(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

/// The bytes of `rest` whose characters satisfy `keep`, from its start.
fn run(rest: &str, keep: impl Fn(char) -> bool) -> usize {
    rest.find(|c| !keep(c)).unwrap_or(rest.len())
}

/// The bytes of the quoted text `rest` starts with, both quotes included. A backslash escapes the next character in
/// a string; a doubled backquote is one in a name.
fn quoted(rest: &str, quote: char) -> Option<usize> {
    let mut chars = rest.char_indices().skip(1).peekable();
    while let Some((at, c)) = chars.next() {
        if c == '\\' && quote == '\'' {
            chars.next()?;
        } else if c == quote {
            if quote == '`' && chars.peek().is_some_and(|(_, next)| *next == quote) {
                chars.next();
            } else {
                return Some(at + c.len_utf8());
            }
        }
    }
    None
}

/// The bytes of the number `rest` starts with: digits, a fraction, an exponent and Spark's type suffix.
fn number(rest: &str) -> usize {
    let digits = |from: usize| run(rest.get(from..).unwrap_or(""), |c| c.is_ascii_digit());
    let mut end = digits(0);
    if rest.get(end..).is_some_and(|r| r.starts_with('.')) {
        end += 1;
        end += digits(end);
    }
    if rest.get(end..).is_some_and(|r| r.starts_with(['e', 'E'])) {
        let sign = usize::from(
            rest.get(end + 1..)
                .is_some_and(|r| r.starts_with(['+', '-'])),
        );
        let power = digits(end + 1 + sign);
        if power > 0 {
            end += 1 + sign + power;
        }
    }
    let suffix = run(rest.get(end..).unwrap_or(""), is_word);
    let known = rest.get(end..end + suffix).is_some_and(|s| {
        ["l", "s", "y", "d", "f", "bd"].contains(&s.to_ascii_lowercase().as_str())
    });
    if known { end + suffix } else { end }
}

fn lex(text: &str) -> Result<Vec<Lexeme>, Problem> {
    let mut out: Vec<Lexeme> = Vec::new();
    let mut at = 0;
    while let Some(rest) = text.get(at..).filter(|r| !r.is_empty()) {
        let first = rest.chars().next().unwrap_or(' ');
        if matches!(first, ' ' | '\t' | '\n' | '\r') {
            at += 1;
            continue;
        }
        if rest.starts_with("--") || rest.starts_with("/*") || rest.starts_with("//") {
            return Err(problem(text, at, "a comment is not allowed"));
        }
        let (token, length) = if first == '\'' {
            let length =
                quoted(rest, '\'').ok_or_else(|| problem(text, at, "the string has no end"))?;
            (Token::Text, length)
        } else if first == '`' {
            let length =
                quoted(rest, '`').ok_or_else(|| problem(text, at, "the name has no end"))?;
            if length == 2 {
                return Err(problem(text, at, "the name is empty"));
            }
            (Token::Quoted, length)
        } else if first == '"' {
            return Err(problem(
                text,
                at,
                "double quotes are not allowed: write a string in single quotes, a name in backquotes",
            ));
        } else if first.is_ascii_digit() {
            let length = number(rest);
            if rest.get(length..).is_some_and(|r| r.starts_with(is_word)) {
                return Err(problem(
                    text,
                    at,
                    "not a number, and a name that starts with a digit is written in backquotes",
                ));
            }
            (Token::Number, length)
        } else if is_word_start(first) {
            let length = run(rest, is_word);
            if rest
                .get(length..)
                .is_some_and(|r| r.starts_with(['\'', '"']))
            {
                return Err(problem(text, at, "a string with a prefix is not allowed"));
            }
            let word = rest.get(..length).unwrap_or("").to_ascii_lowercase();
            (Token::Word(word), length)
        } else if first == ':' {
            let length = 1 + run(rest.get(1..).unwrap_or(""), is_word);
            if rest.get(..length) != Some(":groups") {
                return Err(problem(text, at, "the only placeholder is :groups"));
            }
            (Token::Groups, length)
        } else if let Some(symbol) = SYMBOLS.iter().find(|s| rest.starts_with(**s)) {
            (Token::Symbol(symbol), symbol.len())
        } else {
            return Err(problem(text, at, "a character that is not allowed here"));
        };
        out.push(Lexeme {
            token,
            start: at,
            end: at + length,
        });
        at += length;
    }
    Ok(out)
}

struct Parser<'a> {
    text: &'a str,
    tokens: &'a [Lexeme],
    at: usize,
    depth: usize,
    kind: Kind,
    /// The bytes where a word `col` names the masked column.
    masked: Vec<(usize, usize)>,
}

type Parsed = Result<(), Problem>;

impl Parser<'_> {
    fn token(&self) -> Option<&Token> {
        self.tokens.get(self.at).map(|l| &l.token)
    }

    fn refuse(&self, why: impl Into<String>) -> Problem {
        let byte = self
            .tokens
            .get(self.at)
            .map_or(self.text.len(), |l| l.start);
        problem(self.text, byte, why)
    }

    fn is_symbol(&self, symbols: &[&str]) -> bool {
        matches!(self.token(), Some(Token::Symbol(s)) if symbols.contains(s))
    }

    fn symbol(&mut self, symbols: &[&str]) -> bool {
        let found = self.is_symbol(symbols);
        self.at += usize::from(found);
        found
    }

    fn word(&mut self, words: &[&str]) -> bool {
        let found = matches!(self.token(), Some(Token::Word(w)) if words.contains(&w.as_str()));
        self.at += usize::from(found);
        found
    }

    fn need(&mut self, symbol: &str) -> Parsed {
        if self.symbol(&[symbol]) {
            Ok(())
        } else {
            Err(self.refuse(format!("'{symbol}' is expected")))
        }
    }

    fn need_word(&mut self, word: &str) -> Parsed {
        if self.word(&[word]) {
            Ok(())
        } else {
            Err(self.refuse(format!("{} is expected", word.to_ascii_uppercase())))
        }
    }

    /// `parse` one level deeper.
    fn deeper(&mut self, parse: impl FnOnce(&mut Self) -> Parsed) -> Parsed {
        if self.depth == MAX_DEPTH {
            return Err(self.refuse("the expression nests too deeply"));
        }
        self.depth += 1;
        parse(self)?;
        self.depth -= 1;
        Ok(())
    }

    fn expression(&mut self) -> Parsed {
        self.deeper(|p| {
            p.condition()?;
            while p.word(&["and", "or"]) {
                p.condition()?;
            }
            Ok(())
        })
    }

    /// Any number of `NOT`, then a predicate.
    fn condition(&mut self) -> Parsed {
        while self.word(&["not"]) || self.symbol(&["!"]) {}
        self.operand()?;
        loop {
            if self.symbol(&["<=>", "<=", ">=", "<>", "!=", "==", "=", "<", ">"]) {
                self.operand()?;
            } else if self.word(&["is"]) {
                self.word(&["not"]);
                if self.word(&["distinct"]) {
                    self.need_word("from")?;
                    self.operand()?;
                } else if !self.word(&["null", "true", "false"]) {
                    return Err(self.refuse("NULL, TRUE, FALSE or DISTINCT FROM is expected"));
                }
            } else {
                let negated = self.word(&["not"]);
                if self.word(&["between"]) {
                    self.operand()?;
                    self.need_word("and")?;
                    self.operand()?;
                } else if self.word(&["in"]) {
                    self.need("(")?;
                    self.list(")")?;
                } else if self.word(&["like", "ilike", "rlike"]) {
                    self.operand()?;
                } else if negated {
                    return Err(self.refuse("BETWEEN, IN or LIKE is expected"));
                } else {
                    return Ok(());
                }
            }
        }
    }

    /// Terms joined by arithmetic, bit and `||` operators.
    fn operand(&mut self) -> Parsed {
        loop {
            while self.symbol(&["-", "+", "~"]) {}
            self.primary()?;
            while self.is_symbol(&["[", "."]) {
                if self.symbol(&["["]) {
                    self.expression()?;
                    self.need("]")?;
                } else {
                    self.at += 1;
                    self.name()?;
                }
            }
            if !self.symbol(&["+", "-", "*", "/", "%", "||", "&", "|", "^"]) && !self.word(&["div"])
            {
                return Ok(());
            }
        }
    }

    /// One part of a name after a dot.
    fn name(&mut self) -> Parsed {
        match self.token() {
            Some(Token::Word(_) | Token::Quoted) => {
                self.at += 1;
                if self.is_symbol(&["("]) {
                    self.at -= 1;
                    return Err(self.refuse("a function is named without a schema"));
                }
                Ok(())
            }
            _ => Err(self.refuse("a name is expected")),
        }
    }

    /// One or more expressions, then `end`.
    fn list(&mut self, end: &str) -> Parsed {
        self.expression()?;
        while self.symbol(&[","]) {
            self.expression()?;
        }
        self.need(end)
    }

    fn primary(&mut self) -> Parsed {
        let Some(token) = self.token().cloned() else {
            return Err(self.refuse("the expression ends too early"));
        };
        match token {
            Token::Number | Token::Text => {
                self.at += 1;
                Ok(())
            }
            Token::Quoted => self.name(),
            Token::Groups if self.kind == Kind::RowFilter => {
                self.at += 1;
                Ok(())
            }
            Token::Groups => Err(self.refuse("a mask has no :groups")),
            Token::Symbol("(") => {
                self.at += 1;
                self.expression()?;
                self.need(")")
            }
            Token::Symbol(_) => Err(self.refuse("a value is expected")),
            Token::Word(word) => self.word_value(&word),
        }
    }

    fn word_value(&mut self, word: &str) -> Parsed {
        match word {
            "null" | "true" | "false" => {
                self.at += 1;
                return Ok(());
            }
            "case" => {
                self.at += 1;
                return self.case();
            }
            "cast" | "try_cast" => {
                self.at += 1;
                self.need("(")?;
                self.expression()?;
                self.need_word("as")?;
                self.type_name()?;
                return self.need(")");
            }
            "select" | "with" | "values" | "table" => {
                return Err(self.refuse("a subquery is not allowed"));
            }
            _ => {}
        }
        let next = self.tokens.get(self.at + 1).map(|l| &l.token);
        if next == Some(&Token::Symbol("(")) {
            return self.call(word);
        }
        if matches!(word, "date" | "timestamp") && next == Some(&Token::Text) {
            self.at += 1;
            // `DATE 'today'` and `TIMESTAMP 'now'` are another value every day.
            let literal = self
                .tokens
                .get(self.at)
                .and_then(|l| self.text.get(l.start + 1..l.end));
            if !literal.is_some_and(|l| l.starts_with(|c: char| c.is_ascii_digit())) {
                return Err(self.refuse("a date that starts with its year is expected"));
            }
            self.at += 1;
            return Ok(());
        }
        if RESERVED.contains(&word) {
            return Err(self.refuse(format!(
                "a value is expected, not {} (a column of that name is written in backquotes)",
                word.to_ascii_uppercase()
            )));
        }
        if BARE_FUNCTIONS.contains(&word) {
            return Err(self.refuse(format!(
                "{word} is a function (a column of that name is written in backquotes)"
            )));
        }
        if word == "col"
            && self.kind == Kind::Mask
            && let Some(lexeme) = self.tokens.get(self.at)
        {
            self.masked.push((lexeme.start, lexeme.end));
        }
        self.at += 1;
        Ok(())
    }

    fn call(&mut self, word: &str) -> Parsed {
        if word == "current_user" {
            if self.kind == Kind::Mask {
                return Err(self.refuse("a mask has no current_user()"));
            }
            self.at += 2;
            return self.need(")");
        }
        if FUNCTIONS.binary_search(&word).is_err() {
            return Err(self.refuse(format!("{word}() is not a function a policy may call")));
        }
        self.at += 2;
        if !self.symbol(&[")"]) {
            self.list(")")?;
        }
        if self.word(&["over", "filter", "within", "ignore", "respect"]) {
            self.at -= 1;
            return Err(self.refuse("a window or an aggregate is not allowed"));
        }
        Ok(())
    }

    /// The rest of a `CASE`.
    fn case(&mut self) -> Parsed {
        if !self.word(&["when"]) {
            self.expression()?;
            self.need_word("when")?;
        }
        loop {
            self.expression()?;
            self.need_word("then")?;
            self.expression()?;
            if self.word(&["else"]) {
                self.expression()?;
                return self.need_word("end");
            }
            if self.word(&["end"]) {
                return Ok(());
            }
            self.need_word("when")?;
        }
    }

    fn type_name(&mut self) -> Parsed {
        if !self.word(TYPES) {
            return Err(self.refuse("a type a policy may cast to is expected"));
        }
        if self.symbol(&["("]) {
            loop {
                if self.token() != Some(&Token::Number) {
                    return Err(self.refuse("a number is expected"));
                }
                self.at += 1;
                if !self.symbol(&[","]) {
                    break;
                }
            }
            self.need(")")?;
        }
        Ok(())
    }
}

/// The places to fill in: each `col` and each `:groups`.
fn parse(kind: Kind, text: &str) -> Result<Vec<(usize, usize, bool)>, Problem> {
    if text.trim().is_empty() {
        return Err(problem(text, 0, "the expression is empty"));
    }
    if text.chars().count() > MAX_LENGTH {
        return Err(problem(
            text,
            0,
            "the expression is longer than 4,000 characters",
        ));
    }
    let tokens = lex(text)?;
    let mut parser = Parser {
        text,
        tokens: &tokens,
        at: 0,
        depth: 0,
        kind,
        masked: Vec::new(),
    };
    parser.expression()?;
    if parser.at != tokens.len() {
        return Err(parser.refuse("the expression should end here"));
    }
    let groups = tokens
        .iter()
        .filter(|l| l.token == Token::Groups)
        .map(|l| (l.start, l.end, true));
    let mut places: Vec<_> = parser
        .masked
        .iter()
        .map(|(start, end)| (*start, *end, false))
        .chain(groups)
        .collect();
    places.sort_unstable();
    Ok(places)
}

/// Whether `text` may be a policy's expression.
///
/// # Errors
/// The first [`Problem`].
pub fn check(kind: Kind, text: &str) -> Result<(), Problem> {
    parse(kind, text).map(|_| ())
}

/// `name` as a column name in backquotes.
fn column(name: &str) -> String {
    format!("`{}`", name.replace('`', "``"))
}

/// `groups` as an array of strings.
fn array(groups: &[String]) -> String {
    if groups.is_empty() {
        return "cast(array() AS array<string>)".to_owned();
    }
    let each: Vec<String> = groups
        .iter()
        .map(|g| format!("'{}'", g.replace('\\', "\\\\").replace('\'', "\\'")))
        .collect();
    format!("array({})", each.join(", "))
}

/// `text` with `col` written as `masked` and `:groups` as `groups`.
///
/// # Errors
/// The first [`Problem`] of an expression [`check`] would refuse: a stored one is checked again here.
pub fn specialize(
    kind: Kind,
    text: &str,
    masked: &str,
    groups: &[String],
) -> Result<String, Problem> {
    let mut out = String::with_capacity(text.len());
    let mut from = 0;
    for (start, end, is_groups) in parse(kind, text)? {
        out.push_str(text.get(from..start).unwrap_or(""));
        out.push_str(&if is_groups {
            array(groups)
        } else {
            column(masked)
        });
        from = end;
    }
    out.push_str(text.get(from..).unwrap_or(""));
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_function_list_is_sorted() {
        assert!(FUNCTIONS.is_sorted_by(|a, b| a < b));
    }

    #[test]
    fn scalar_expressions_are_taken() {
        for mask in [
            "'***'",
            "sha2(col, 256)",
            "concat('***', right(col, 4))",
            "NULL",
            "case when country = 'DE' then col else '***' end",
            "CASE country WHEN 'DE' THEN col WHEN 'FR' THEN 'x' END",
            "cast(round(col, -3) AS decimal(10, 2))",
            "regexp_replace(col, '\\\\d', '#')",
            "'it\\'s; -- not a comment'",
            "col.street[0] || `a``b`",
            "1.5e3 + 10L - -col % 2 div 3",
            "date_trunc('MONTH', col)",
            "if(col is not distinct from DATE '2026-01-01', null, col)",
        ] {
            assert_eq!(check(Kind::Mask, mask), Ok(()), "{mask}");
        }
        for filter in [
            "owner = current_user()",
            "array_contains(:groups, region)",
            "NOT (a > 1 AND b <= 2) OR c IS NULL",
            "region NOT IN ('eu', 'us') and name not like 'x%' and n between 1 and 5",
            "true",
        ] {
            assert_eq!(check(Kind::RowFilter, filter), Ok(()), "{filter}");
        }
    }

    #[test]
    fn everything_else_is_refused() {
        for (text, why) in [
            ("", "empty"),
            ("  ", "empty"),
            ("(select 1)", "subquery"),
            ("a in (select b from c)", "subquery"),
            ("exists(select 1)", "exists()"),
            ("rand() < 0.5", "rand()"),
            ("uuid() = a", "uuid()"),
            ("sum(a) > 1", "sum()"),
            ("my_udf(a)", "my_udf()"),
            ("main.hr.f(a)", "without a schema"),
            ("`f`(a)", "without a schema"),
            ("row_number() over (order by a) = 1", "row_number()"),
            ("abs(a) over (partition by b) = 1", "window"),
            ("a) or (true", "should end here"),
            ("(a", "')' is expected"),
            ("a = 1; drop table x", "not allowed here"),
            ("a = 1 -- x", "comment"),
            ("a = /* x */ 1", "comment"),
            ("a = \"x\"", "double quotes"),
            ("a = r'\\'", "prefix"),
            ("a = 'x", "has no end"),
            ("a = 'x\\'", "has no end"),
            ("`a", "has no end"),
            ("a = :other", ":groups"),
            ("a = current_date", "is a function"),
            ("a = current_timestamp()", "current_timestamp()"),
            ("a = current_user", "is a function"),
            ("a = current_user(1)", "')' is expected"),
            ("a = timestamp 'now'", "year"),
            ("a =", "too early"),
            ("a = = 1", "a value is expected"),
            ("a b", "should end here"),
            ("a = 1x", "not a number"),
            ("cast(a as array<int>) = b", "type"),
            ("a = {{b}}", "not allowed here"),
            ("a = é", "not allowed here"),
            ("from = 1", "backquotes"),
            ("a not 1", "BETWEEN"),
            ("*", "a value is expected"),
        ] {
            let refused = check(Kind::RowFilter, text).map_err(|p| p.to_string());
            assert!(
                refused.as_ref().is_err_and(|p| p.contains(why)),
                "{text}: {refused:?}"
            );
        }
        assert!(check(Kind::Mask, "array_contains(:groups, col)").is_err());
        assert!(check(Kind::Mask, "current_user()").is_err());
    }

    #[test]
    fn a_problem_names_its_character() {
        let refused = check(Kind::RowFilter, "'é' = rand()").map_err(|p| p.at);
        assert_eq!(refused, Err(7));
    }

    #[test]
    fn length_and_depth_are_bounded() {
        assert!(check(Kind::Mask, &format!("'{}'", "x".repeat(MAX_LENGTH - 2))).is_ok());
        assert!(check(Kind::Mask, &format!("'{}'", "x".repeat(MAX_LENGTH - 1))).is_err());
        let deep = |n: usize| format!("{}1{}", "(".repeat(n), ")".repeat(n));
        assert!(check(Kind::Mask, &deep(MAX_DEPTH - 1)).is_ok());
        assert!(check(Kind::Mask, &deep(1_900)).is_err());
        assert!(
            check(
                Kind::Mask,
                &format!("{}1", "-".repeat(3_000).replace("--", "- "))
            )
            .is_ok()
        );
    }

    #[test]
    fn the_places_are_filled_in() {
        let written = |kind, text, groups: &[&str]| {
            let groups: Vec<String> = groups.iter().map(|g| (*g).to_owned()).collect();
            specialize(kind, text, "e`mail", &groups).unwrap_or_else(|p| p.to_string())
        };
        assert_eq!(
            written(Kind::Mask, "concat('col', COL, `col`, a.col, col.b)", &[]),
            "concat('col', `e``mail`, `col`, a.col, `e``mail`.b)"
        );
        assert_eq!(
            written(
                Kind::RowFilter,
                "array_contains(:groups, col) or ':groups' = a",
                &["it's", "a\\"]
            ),
            "array_contains(array('it\\'s', 'a\\\\'), col) or ':groups' = a"
        );
        assert_eq!(
            written(Kind::RowFilter, "array_contains(:groups, a)", &[]),
            "array_contains(cast(array() AS array<string>), a)"
        );
        assert!(specialize(Kind::RowFilter, "a) or (true", "", &[]).is_err());
    }
}
