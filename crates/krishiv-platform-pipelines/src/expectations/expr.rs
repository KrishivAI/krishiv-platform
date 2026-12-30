// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The expression of a data check.
//!
//! A check's text never reaches a query. It is read here into a small tree of allowed forms, and the query gets the
//! text that is printed from the tree: every column quoted, every operation in brackets. What the grammar has no form
//! for is refused, so a subquery, an aggregate, a window, a user's own function and a value that changes between two
//! readers cannot be written.

use std::collections::BTreeSet;
use std::fmt::Write as _;

/// The most characters of an expression.
pub(crate) const MAX_EXPRESSION: usize = 1000;
/// The deepest nesting of an expression.
const MAX_DEPTH: usize = 48;

/// The functions a check may call: built in, scalar, and the same for every reader of the same row.
const FUNCTIONS: [&str; 45] = [
    "abs",
    "array_contains",
    "ceil",
    "ceiling",
    "char_length",
    "coalesce",
    "concat",
    "contains",
    "date_add",
    "date_sub",
    "datediff",
    "day",
    "dayofmonth",
    "endswith",
    "floor",
    "greatest",
    "hour",
    "if",
    "ifnull",
    "instr",
    "isnan",
    "isnotnull",
    "isnull",
    "least",
    "length",
    "lower",
    "ltrim",
    "minute",
    "mod",
    "month",
    "nullif",
    "nvl",
    "pow",
    "power",
    "replace",
    "round",
    "rtrim",
    "second",
    "sign",
    "size",
    "sqrt",
    "startswith",
    "substring",
    "trim",
    "upper",
];

/// The functions whose result can be the answer of a check.
const ANSWERS: [&str; 11] = [
    "array_contains",
    "coalesce",
    "contains",
    "endswith",
    "if",
    "ifnull",
    "isnan",
    "isnotnull",
    "isnull",
    "nvl",
    "startswith",
];

/// The types of a `CAST`.
const TYPES: [&str; 13] = [
    "bigint",
    "binary",
    "boolean",
    "date",
    "decimal",
    "double",
    "float",
    "int",
    "integer",
    "smallint",
    "string",
    "timestamp",
    "tinyint",
];

/// The words that are never read as a column unless they are quoted.
const RESERVED: [&str; 24] = [
    "and", "as", "between", "by", "case", "cast", "distinct", "else", "end", "exists", "from",
    "in", "is", "like", "not", "null", "or", "over", "rlike", "select", "then", "when", "where",
    "with",
];

/// An expression that was read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Expression {
    /// The text that goes into a query.
    pub(crate) sql: String,
    /// The columns it reads: the first part of each name, in lower case.
    pub(crate) columns: BTreeSet<String>,
}

/// Reads `text`, or says why it is not a check.
pub(crate) fn parse(text: &str) -> Result<Expression, String> {
    if text.chars().count() > MAX_EXPRESSION {
        return Err(format!("is longer than {MAX_EXPRESSION} characters"));
    }
    let mut parser = Parser {
        tokens: tokens(text)?,
        at: 0,
        depth: 0,
        columns: BTreeSet::new(),
    };
    let node = parser.or()?;
    if let Some(token) = parser.tokens.get(parser.at) {
        return Err(format!("has `{}` where it should end", token.shown()));
    }
    if !node.answers {
        return Err("is not true or false".to_owned());
    }
    Ok(Expression {
        sql: node.sql,
        columns: parser.columns,
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Token {
    /// A name or a keyword, as written.
    Word(String),
    /// A name in backticks, without them.
    Quoted(String),
    Number(String),
    /// A string, without its quotes.
    Text(String),
    Symbol(&'static str),
}

impl Token {
    fn shown(&self) -> String {
        match self {
            Self::Word(w) | Self::Quoted(w) | Self::Number(w) => w.clone(),
            Self::Text(t) => format!("'{t}'"),
            Self::Symbol(s) => (*s).to_owned(),
        }
    }
}

/// Longest first, so that `<=` is not read as `<`.
const SYMBOLS: [&str; 18] = [
    "<=>", "<=", ">=", "<>", "!=", "==", "||", "=", "<", ">", "+", "-", "*", "/", "%", "(", ")",
    ",",
];

fn tokens(text: &str) -> Result<Vec<Token>, String> {
    let mut tokens = Vec::new();
    let mut rest = text.trim_start();
    while let Some(first) = rest.chars().next() {
        if rest.starts_with("--") || rest.starts_with("/*") {
            return Err("may not hold a comment".to_owned());
        }
        let used = if first.is_ascii_alphabetic() || first == '_' {
            let end = rest
                .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                .unwrap_or(rest.len());
            tokens.push(Token::Word(rest[..end].to_owned()));
            end
        } else if first.is_ascii_digit() {
            let end = number_end(rest)?;
            tokens.push(Token::Number(rest[..end].to_owned()));
            end
        } else if first == '`' {
            let end = rest[1..]
                .find('`')
                .ok_or("has a backtick without its end")?;
            let name = &rest[1..=end];
            // Two backticks in a row are one in a name; no name here may hold one.
            if name.is_empty() || rest[end + 2..].starts_with('`') {
                return Err("has a column name that cannot be read".to_owned());
            }
            tokens.push(Token::Quoted(name.to_owned()));
            end + 2
        } else if first == '\'' {
            let end = rest[1..].find('\'').ok_or("has a string without its end")?;
            let value = &rest[1..=end];
            // How a quote or a backslash in a string is read depends on the engine's settings.
            if value.contains('\\') || rest[end + 2..].starts_with('\'') {
                return Err("may not hold a backslash or a quote in a string".to_owned());
            }
            tokens.push(Token::Text(value.to_owned()));
            end + 2
        } else if let Some(symbol) = SYMBOLS.iter().find(|s| rest.starts_with(**s)) {
            tokens.push(Token::Symbol(symbol));
            symbol.len()
        } else if first == '.' {
            tokens.push(Token::Symbol("."));
            1
        } else {
            return Err(format!("may not hold `{first}`"));
        };
        rest = rest[used..].trim_start();
    }
    Ok(tokens)
}

/// Where the number at the start of `rest` ends: digits, a fraction and an exponent.
fn number_end(rest: &str) -> Result<usize, String> {
    let bytes = rest.as_bytes();
    let digits = |mut at: usize| {
        while bytes.get(at).is_some_and(u8::is_ascii_digit) {
            at += 1;
        }
        at
    };
    let mut end = digits(0);
    if bytes.get(end) == Some(&b'.') {
        end = digits(end + 1);
    }
    if matches!(bytes.get(end), Some(b'e' | b'E')) {
        let sign = usize::from(matches!(bytes.get(end + 1), Some(b'+' | b'-')));
        let after = digits(end + 1 + sign);
        if after > end + 1 + sign {
            end = after;
        }
    }
    if bytes
        .get(end)
        .is_some_and(|b| b.is_ascii_alphanumeric() || *b == b'_')
    {
        return Err("has a number that cannot be read".to_owned());
    }
    Ok(end)
}

/// A part of an expression as it is printed.
struct Node {
    sql: String,
    /// Whether it can be true or false.
    answers: bool,
}

impl Node {
    fn answer(sql: String) -> Self {
        Self { sql, answers: true }
    }

    fn value(sql: String) -> Self {
        Self {
            sql,
            answers: false,
        }
    }
}

struct Parser {
    tokens: Vec<Token>,
    at: usize,
    depth: usize,
    columns: BTreeSet<String>,
}

impl Parser {
    fn keyword(&mut self, word: &str) -> bool {
        let found = matches!(self.tokens.get(self.at), Some(Token::Word(w)) if w.eq_ignore_ascii_case(word));
        self.at += usize::from(found);
        found
    }

    fn symbol(&mut self, symbol: &str) -> bool {
        let found = matches!(self.tokens.get(self.at), Some(Token::Symbol(s)) if *s == symbol);
        self.at += usize::from(found);
        found
    }

    fn one_of(&mut self, symbols: &[&'static str]) -> Option<&'static str> {
        symbols.iter().copied().find(|s| self.symbol(s))
    }

    fn expect(&mut self, symbol: &str) -> Result<(), String> {
        if self.symbol(symbol) {
            Ok(())
        } else {
            Err(format!("needs `{symbol}` {}", self.here()))
        }
    }

    fn expect_keyword(&mut self, word: &str) -> Result<(), String> {
        if self.keyword(word) {
            Ok(())
        } else {
            Err(format!("needs `{word}` {}", self.here()))
        }
    }

    fn here(&self) -> String {
        match self.tokens.get(self.at) {
            Some(token) => format!("before `{}`", token.shown()),
            None => "at its end".to_owned(),
        }
    }

    fn deeper(&mut self) -> Result<(), String> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return Err("is nested too deeply".to_owned());
        }
        Ok(())
    }

    fn or(&mut self) -> Result<Node, String> {
        self.deeper()?;
        let mut node = self.and()?;
        while self.keyword("or") {
            let right = self.and()?;
            node = Node::answer(format!("({} OR {})", node.sql, right.sql));
        }
        self.depth -= 1;
        Ok(node)
    }

    fn and(&mut self) -> Result<Node, String> {
        let mut node = self.not()?;
        while self.keyword("and") {
            let right = self.not()?;
            node = Node::answer(format!("({} AND {})", node.sql, right.sql));
        }
        Ok(node)
    }

    fn not(&mut self) -> Result<Node, String> {
        if self.keyword("not") {
            self.deeper()?;
            let inner = self.not()?;
            self.depth -= 1;
            return Ok(Node::answer(format!("(NOT {})", inner.sql)));
        }
        self.predicate()
    }

    fn predicate(&mut self) -> Result<Node, String> {
        let left = self.sum()?;
        if let Some(op) = self.one_of(&["<=>", "<=", ">=", "<>", "!=", "==", "=", "<", ">"]) {
            let right = self.sum()?;
            return Ok(Node::answer(format!("({} {op} {})", left.sql, right.sql)));
        }
        if self.keyword("is") {
            let not = if self.keyword("not") { "NOT " } else { "" };
            let what = if self.keyword("null") {
                "NULL".to_owned()
            } else if self.keyword("true") {
                "TRUE".to_owned()
            } else if self.keyword("false") {
                "FALSE".to_owned()
            } else if self.keyword("distinct") {
                self.expect_keyword("from")?;
                format!("DISTINCT FROM {}", self.sum()?.sql)
            } else {
                return Err(format!("needs `null` {}", self.here()));
            };
            return Ok(Node::answer(format!("({} IS {not}{what})", left.sql)));
        }
        let not = if self.keyword("not") { "NOT " } else { "" };
        if self.keyword("in") {
            self.expect("(")?;
            let list = self.list()?;
            return Ok(Node::answer(format!(
                "({} {not}IN ({}))",
                left.sql,
                list.join(", ")
            )));
        }
        if self.keyword("between") {
            let low = self.sum()?;
            self.expect_keyword("and")?;
            let high = self.sum()?;
            return Ok(Node::answer(format!(
                "({} {not}BETWEEN {} AND {})",
                left.sql, low.sql, high.sql
            )));
        }
        for like in ["like", "rlike"] {
            if self.keyword(like) {
                let pattern = self.sum()?;
                return Ok(Node::answer(format!(
                    "({} {not}{} {})",
                    left.sql,
                    like.to_ascii_uppercase(),
                    pattern.sql
                )));
            }
        }
        if !not.is_empty() {
            return Err(format!("needs `in`, `between` or `like` {}", self.here()));
        }
        Ok(left)
    }

    /// The expressions of a list whose `(` was read, with its `)`.
    fn list(&mut self) -> Result<Vec<String>, String> {
        let mut list = vec![self.or()?.sql];
        while self.symbol(",") {
            list.push(self.or()?.sql);
        }
        self.expect(")")?;
        Ok(list)
    }

    fn sum(&mut self) -> Result<Node, String> {
        let mut node = self.product()?;
        while let Some(op) = self.one_of(&["+", "-", "||"]) {
            let right = self.product()?;
            node = Node::value(format!("({} {op} {})", node.sql, right.sql));
        }
        Ok(node)
    }

    fn product(&mut self) -> Result<Node, String> {
        let mut node = self.unary()?;
        while let Some(op) = self.one_of(&["*", "/", "%"]) {
            let right = self.unary()?;
            node = Node::value(format!("({} {op} {})", node.sql, right.sql));
        }
        Ok(node)
    }

    fn unary(&mut self) -> Result<Node, String> {
        if self.symbol("-") {
            self.deeper()?;
            let inner = self.unary()?;
            self.depth -= 1;
            // With a space, so that two of them are not a comment.
            return Ok(Node::value(format!("(- {})", inner.sql)));
        }
        self.primary()
    }

    fn primary(&mut self) -> Result<Node, String> {
        let Some(token) = self.tokens.get(self.at).cloned() else {
            return Err("ends too early".to_owned());
        };
        self.at += 1;
        match token {
            Token::Number(n) => Ok(Node::value(n)),
            Token::Text(t) => Ok(Node::value(format!("'{t}'"))),
            Token::Symbol("(") => {
                let inner = self.or()?;
                self.expect(")")?;
                Ok(inner)
            }
            Token::Symbol(s) => Err(format!("may not have `{s}` here")),
            Token::Quoted(name) => self.column(&name),
            Token::Word(word) => self.word(&word),
        }
    }

    fn word(&mut self, word: &str) -> Result<Node, String> {
        let lower = word.to_ascii_lowercase();
        match lower.as_str() {
            "true" | "false" => return Ok(Node::answer(lower.to_ascii_uppercase())),
            "null" => return Ok(Node::answer("NULL".to_owned())),
            "case" => return self.case(),
            "cast" => return self.cast(),
            "date" | "timestamp" => {
                if let Some(Token::Text(value)) = self.tokens.get(self.at) {
                    let sql = format!("{} '{value}'", lower.to_ascii_uppercase());
                    self.at += 1;
                    return Ok(Node::value(sql));
                }
            }
            _ => {}
        }
        if self.symbol("(") {
            if !FUNCTIONS.contains(&lower.as_str()) {
                return Err(format!(
                    "calls `{word}`, which a check may not call: only built-in functions of one row that give the same \
                     answer to everybody"
                ));
            }
            let args = self.list()?;
            let sql = format!("{lower}({})", args.join(", "));
            return Ok(if ANSWERS.contains(&lower.as_str()) {
                Node::answer(sql)
            } else {
                Node::value(sql)
            });
        }
        if RESERVED.contains(&lower.as_str()) {
            return Err(format!("may not have `{word}` here"));
        }
        self.column(word)
    }

    /// The column `name`, with the fields that follow it. A column can hold true or false.
    fn column(&mut self, name: &str) -> Result<Node, String> {
        self.columns.insert(name.to_lowercase());
        let mut sql = format!("`{name}`");
        while self.symbol(".") {
            match self.tokens.get(self.at) {
                Some(Token::Word(field) | Token::Quoted(field)) => {
                    let _ = write!(sql, ".`{field}`");
                    self.at += 1;
                }
                _ => return Err(format!("needs a field name {}", self.here())),
            }
        }
        Ok(Node::answer(sql))
    }

    fn case(&mut self) -> Result<Node, String> {
        let mut sql = "CASE".to_owned();
        if !self.keyword("when") {
            let _ = write!(sql, " {}", self.or()?.sql);
            self.expect_keyword("when")?;
        }
        loop {
            let when = self.or()?;
            self.expect_keyword("then")?;
            let then = self.or()?;
            let _ = write!(sql, " WHEN {} THEN {}", when.sql, then.sql);
            if !self.keyword("when") {
                break;
            }
        }
        if self.keyword("else") {
            let _ = write!(sql, " ELSE {}", self.or()?.sql);
        }
        self.expect_keyword("end")?;
        sql.push_str(" END");
        Ok(Node::answer(sql))
    }

    fn cast(&mut self) -> Result<Node, String> {
        self.expect("(")?;
        let value = self.or()?;
        self.expect_keyword("as")?;
        let Some(Token::Word(name)) = self.tokens.get(self.at) else {
            return Err(format!("needs a type {}", self.here()));
        };
        let lower = name.to_ascii_lowercase();
        if !TYPES.contains(&lower.as_str()) {
            return Err(format!("casts to `{name}`, which a check may not"));
        }
        self.at += 1;
        let mut kind = lower.to_ascii_uppercase();
        if self.symbol("(") {
            let mut sizes = Vec::new();
            loop {
                let Some(Token::Number(n)) = self.tokens.get(self.at) else {
                    return Err(format!("needs a number {}", self.here()));
                };
                sizes.push(n.clone());
                self.at += 1;
                if !self.symbol(",") {
                    break;
                }
            }
            self.expect(")")?;
            let _ = write!(kind, "({})", sizes.join(", "));
        }
        self.expect(")")?;
        let sql = format!("CAST({} AS {kind})", value.sql);
        Ok(if lower == "boolean" {
            Node::answer(sql)
        } else {
            Node::value(sql)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sql(text: &str) -> Result<String, String> {
        parse(text).map(|e| e.sql)
    }

    #[test]
    fn an_expression_is_printed_from_what_was_read() {
        for (text, printed) in [
            ("amount > 0", "(`amount` > 0)"),
            (
                "a = 1 or b <> 'x' and not c",
                "((`a` = 1) OR ((`b` <> 'x') AND (NOT `c`)))",
            ),
            ("a + b * -2 >= 1.5e3", "((`a` + (`b` * (- 2))) >= 1.5e3)"),
            ("`order id` IS NOT NULL", "(`order id` IS NOT NULL)"),
            (
                "Status IN ('new', 'paid') AND at between date '2026-01-01' and date '2026-12-31'",
                "((`Status` IN ('new', 'paid')) AND (`at` BETWEEN DATE '2026-01-01' AND DATE '2026-12-31'))",
            ),
            ("LENGTH(address.zip) = 5", "(length(`address`.`zip`) = 5)"),
            ("name not like 'a%'", "(`name` NOT LIKE 'a%')"),
            (
                "case when a > 0 then b else true end",
                "CASE WHEN (`a` > 0) THEN `b` ELSE TRUE END",
            ),
            (
                "cast(price as decimal(10, 2)) > 0",
                "(CAST(`price` AS DECIMAL(10, 2)) > 0)",
            ),
        ] {
            assert_eq!(sql(text), Ok(printed.to_owned()), "{text}");
        }
    }

    #[test]
    fn the_columns_are_those_that_are_read() -> Result<(), String> {
        let read = parse("Amount > 0 and lower(address.city) = region")?;
        assert_eq!(
            read.columns.into_iter().collect::<Vec<_>>(),
            ["address", "amount", "region"]
        );
        Ok(())
    }

    #[test]
    fn what_could_read_more_or_answer_otherwise_is_refused() {
        for text in [
            "true) FROM other --",
            "a > 0) OR (1 = 1",
            "a > 0; drop table t",
            "a in (select a from other)",
            "exists (select 1)",
            "(select max(a) from t) > 0",
            "sum(a) > 0",
            "count(*) > 0",
            "row_number() over (order by a) = 1",
            "explode(a) > 0",
            "my_udf(a)",
            "rand() < 0.5",
            "a < now()",
            "owner = current_user()",
            "a > 0 /* x */",
            "name = 'a\\' or 1=1'",
            "name = 'it''s'",
            "`a``b` > 0",
            "a > 0 b",
            "amount + 1",
            "'x'",
            "a >",
            "",
            "${x} > 0",
            "a > 0 -- x",
        ] {
            assert!(parse(text).is_err(), "{text}");
        }
        assert!(parse(&format!("a = '{}'", "x".repeat(MAX_EXPRESSION))).is_err());
        assert!(parse(&format!("{}a{}", "(".repeat(100), ")".repeat(100))).is_err());
    }
}
