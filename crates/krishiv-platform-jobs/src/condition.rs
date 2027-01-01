// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The expression of a `condition` task: a strict subset of CEL, so that an expression valid today stays valid, with
//! the same result, if a CEL library replaces this module. No functions of time and no user code.
//!
//! ```text
//! or       = and { "||" and }
//! and      = relation { "&&" relation }
//! relation = unary [ ("==" | "!=" | "<" | "<=" | ">" | ">=") unary | "in" list ]
//! unary    = "!" unary | literal | reference | "size" "(" or ")" | "(" or ")"
//! literal  = "true" | "false" | "null" | ["-"] integer | ["-"] decimal | string
//! reference = "params" "." name | "tasks" "." name "." ("state" | "values" "." name)
//! list     = "[" [ literal { "," literal } ] "]"
//! ```
//!
//! **Where it is stricter than CEL.** Values of two different types are never compared (an integer and a decimal
//! included); only `null` may be compared with anything, with `==` and `!=`. Booleans are not ordered. A
//! comparison is not chained. A parameter is a string.

use serde_json::Value;

/// The most bytes of an expression.
pub const MAX_EXPRESSION_BYTES: usize = 4096;
/// The most levels of `!`, `(` and `size(` inside each other.
const MAX_DEPTH: usize = 64;
/// The words CEL keeps for itself: none is a name.
const RESERVED: &[&str] = &[
    "as",
    "break",
    "const",
    "continue",
    "else",
    "false",
    "for",
    "function",
    "if",
    "import",
    "in",
    "let",
    "loop",
    "namespace",
    "null",
    "package",
    "return",
    "true",
    "var",
    "void",
    "while",
];

/// Why an expression does not parse.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("at byte {at}: {message}")]
pub struct ParseError {
    /// The byte of the expression where the problem starts.
    pub at: usize,
    /// What is wrong.
    pub message: String,
}

/// Why an expression has no result. No message holds a value: values come from users' data.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum EvalError {
    /// The run has no parameter of this name.
    #[error("the run has no parameter `{0}`")]
    NoParameter(String),
    /// The task wrote no value of this name, or has not ended.
    #[error("task `{task}` has no value `{name}`")]
    NoValue {
        /// The task.
        task: String,
        /// The value's name.
        name: String,
    },
    /// The task has no state yet.
    #[error("task `{0}` has no state")]
    NoState(String),
    /// Two values that cannot be compared, or an operand of the wrong type.
    #[error("`{0}` is not defined for these types")]
    Types(&'static str),
    /// The whole expression is not `true` or `false`.
    #[error("the expression's result is not true or false")]
    NotBool,
}

/// What an expression can read.
pub trait Scope {
    /// A parameter of the run.
    fn parameter(&self, name: &str) -> Option<&str>;
    /// The state of a task of the run, as the API spells it.
    fn state(&self, task: &str) -> Option<&str>;
    /// A value the task wrote.
    fn value(&self, task: &str, name: &str) -> Option<&Value>;
}

/// A value an expression reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reference {
    /// `params.<name>`.
    Parameter(String),
    /// `tasks.<task>.state`.
    State(String),
    /// `tasks.<task>.values.<name>`.
    Value {
        /// The task.
        task: String,
        /// The value's name.
        name: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Op {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

impl Op {
    const fn text(self) -> &'static str {
        match self {
            Self::Eq => "==",
            Self::Ne => "!=",
            Self::Lt => "<",
            Self::Le => "<=",
            Self::Gt => ">",
            Self::Ge => ">=",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
enum Node {
    Literal(Value),
    Read(Reference),
    Size(Box<Node>),
    Not(Box<Node>),
    Compare(Op, Box<Node>, Box<Node>),
    In(Box<Node>, Vec<Value>),
    And(Vec<Node>),
    Or(Vec<Node>),
}

/// A parsed expression.
#[derive(Debug, Clone, PartialEq)]
pub struct Expression {
    root: Node,
}

#[derive(Debug, Clone, PartialEq)]
enum Token {
    Name(String),
    Literal(Value),
    Symbol(&'static str),
}

/// Longest first, so that `<=` is not read as `<`.
const SYMBOLS: &[&str] = &[
    "==", "!=", "<=", ">=", "&&", "||", "<", ">", "!", "(", ")", "[", "]", ",", ".", "-",
];

fn fail<T>(at: usize, message: impl Into<String>) -> Result<T, ParseError> {
    Err(ParseError {
        at,
        message: message.into(),
    })
}

fn tokens(text: &str) -> Result<Vec<(usize, Token)>, ParseError> {
    let mut out = Vec::new();
    let mut at = 0;
    while let Some(rest) = text.get(at..)
        && let Some(c) = rest.chars().next()
    {
        if matches!(c, ' ' | '\t' | '\r' | '\n') {
            at += 1;
        } else if c.is_ascii_alphabetic() || c == '_' {
            let len = rest
                .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                .unwrap_or(rest.len());
            let word = rest.get(..len).unwrap_or(rest);
            let token = match word {
                "true" => Token::Literal(Value::Bool(true)),
                "false" => Token::Literal(Value::Bool(false)),
                "null" => Token::Literal(Value::Null),
                "in" => Token::Symbol("in"),
                _ => Token::Name(String::from(word)),
            };
            out.push((at, token));
            at += len;
        } else if c.is_ascii_digit() {
            let (value, len) = number(rest, at)?;
            out.push((at, Token::Literal(value)));
            at += len;
        } else if c == '"' || c == '\'' {
            let (value, len) = string(rest, c, at)?;
            out.push((at, Token::Literal(Value::String(value))));
            at += len;
        } else if let Some(symbol) = SYMBOLS.iter().find(|s| rest.starts_with(**s)) {
            out.push((at, Token::Symbol(symbol)));
            at += symbol.len();
        } else {
            return fail(at, format!("`{c}` is not part of an expression"));
        }
    }
    Ok(out)
}

/// An integer or a decimal at the start of `rest`, and its length. A sign is read by the parser.
fn number(rest: &str, at: usize) -> Result<(Value, usize), ParseError> {
    let digits = |s: &str| s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len());
    let mut len = digits(rest);
    let mut decimal = false;
    if let Some(after) = rest.get(len..).and_then(|r| r.strip_prefix('.'))
        && digits(after) > 0
    {
        len += 1 + digits(after);
        decimal = true;
    }
    if rest
        .get(len..)
        .and_then(|r| r.chars().next())
        .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.')
    {
        return fail(at, "a number is digits, with at most one decimal point");
    }
    let text = rest.get(..len).unwrap_or_default();
    let value = if decimal {
        text.parse::<f64>()
            .ok()
            .and_then(serde_json::Number::from_f64)
            .map(Value::Number)
    } else {
        text.parse::<i64>().ok().map(Value::from)
    };
    match value {
        Some(value) => Ok((value, len)),
        None => fail(at, "the number is too large"),
    }
}

/// A quoted string at the start of `rest`, and its length with the quotes.
fn string(rest: &str, quote: char, at: usize) -> Result<(String, usize), ParseError> {
    let mut value = String::new();
    let mut chars = rest.char_indices().skip(1);
    while let Some((i, c)) = chars.next() {
        match c {
            c if c == quote => {
                // CEL reads three quotes as the start of another kind of string.
                if i == 1 && rest.get(2..).is_some_and(|r| r.starts_with(quote)) {
                    return fail(at, "three quotes in a row are not supported");
                }
                return Ok((value, i + c.len_utf8()));
            }
            '\\' => value.push(match chars.next().map(|(_, c)| c) {
                Some(c @ ('\\' | '"' | '\'')) => c,
                Some('n') => '\n',
                Some('r') => '\r',
                Some('t') => '\t',
                _ => return fail(at + i, "the escapes are \\\\ \\\" \\' \\n \\r and \\t"),
            }),
            '\n' | '\r' => return fail(at, "a string ends on the line it starts"),
            c => value.push(c),
        }
    }
    fail(at, "the string has no closing quote")
}

struct Parser {
    tokens: Vec<(usize, Token)>,
    next: usize,
    end: usize,
    depth: usize,
}

impl Parser {
    fn at(&self) -> usize {
        self.tokens.get(self.next).map_or(self.end, |t| t.0)
    }

    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.next).map(|t| &t.1)
    }

    fn take(&mut self) -> Option<Token> {
        let token = self.peek().cloned();
        self.next += usize::from(token.is_some());
        token
    }

    fn eat(&mut self, symbol: &str) -> bool {
        let found = matches!(self.peek(), Some(Token::Symbol(s)) if *s == symbol);
        self.next += usize::from(found);
        found
    }

    fn expect(&mut self, symbol: &str) -> Result<(), ParseError> {
        if self.eat(symbol) {
            Ok(())
        } else {
            fail(self.at(), format!("`{symbol}` is expected here"))
        }
    }

    fn or(&mut self) -> Result<Node, ParseError> {
        let mut parts = vec![self.and()?];
        while self.eat("||") {
            parts.push(self.and()?);
        }
        Ok(one_or(parts, Node::Or))
    }

    fn and(&mut self) -> Result<Node, ParseError> {
        let mut parts = vec![self.relation()?];
        while self.eat("&&") {
            parts.push(self.relation()?);
        }
        Ok(one_or(parts, Node::And))
    }

    fn operator(&mut self) -> Option<Op> {
        [Op::Eq, Op::Ne, Op::Le, Op::Ge, Op::Lt, Op::Gt]
            .into_iter()
            .find(|op| self.eat(op.text()))
    }

    fn relation(&mut self) -> Result<Node, ParseError> {
        let left = self.unary()?;
        let node = if let Some(op) = self.operator() {
            Node::Compare(op, Box::new(left), Box::new(self.unary()?))
        } else if self.eat("in") {
            Node::In(Box::new(left), self.list()?)
        } else {
            return Ok(left);
        };
        let at = self.at();
        if self.operator().is_some() || self.eat("in") {
            return fail(at, "a comparison is not chained: use `&&` or parentheses");
        }
        Ok(node)
    }

    fn deeper<T>(
        &mut self,
        inner: impl FnOnce(&mut Self) -> Result<T, ParseError>,
    ) -> Result<T, ParseError> {
        if self.depth == MAX_DEPTH {
            return fail(self.at(), "the expression is nested too deeply");
        }
        self.depth += 1;
        let result = inner(self);
        self.depth -= 1;
        result
    }

    fn unary(&mut self) -> Result<Node, ParseError> {
        let at = self.at();
        match self.take() {
            Some(Token::Symbol("!")) => Ok(Node::Not(Box::new(self.deeper(Self::unary)?))),
            Some(Token::Symbol("(")) => {
                let node = self.deeper(Self::or)?;
                self.expect(")")?;
                Ok(node)
            }
            Some(Token::Symbol("-")) => Ok(Node::Literal(self.negative(at)?)),
            Some(Token::Literal(value)) => Ok(Node::Literal(value)),
            Some(Token::Name(name)) => match name.as_str() {
                "size" => {
                    self.expect("(")?;
                    let node = self.deeper(Self::or)?;
                    self.expect(")")?;
                    Ok(Node::Size(Box::new(node)))
                }
                "params" => {
                    self.expect(".")?;
                    Ok(Node::Read(Reference::Parameter(self.name()?)))
                }
                "tasks" => self.task(),
                _ => fail(at, "a name is `params.<name>`, `tasks.<key>` or `size(…)`"),
            },
            _ => fail(at, "a value is expected here"),
        }
    }

    fn negative(&mut self, at: usize) -> Result<Value, ParseError> {
        let value = match self.take() {
            Some(Token::Literal(Value::Number(n))) => match n.as_i64() {
                Some(i) => Some(Value::from(-i)),
                None => n
                    .as_f64()
                    .and_then(|f| serde_json::Number::from_f64(-f))
                    .map(Value::Number),
            },
            _ => None,
        };
        value.map_or_else(|| fail(at, "`-` is only the sign of a number"), Ok)
    }

    fn task(&mut self) -> Result<Node, ParseError> {
        self.expect(".")?;
        let task = self.name()?;
        self.expect(".")?;
        let at = self.at();
        match self.name()?.as_str() {
            "state" => Ok(Node::Read(Reference::State(task))),
            "values" => {
                self.expect(".")?;
                let name = self.name()?;
                Ok(Node::Read(Reference::Value { task, name }))
            }
            _ => fail(at, "a task has `state` and `values.<name>`"),
        }
    }

    fn name(&mut self) -> Result<String, ParseError> {
        let at = self.at();
        match self.take() {
            Some(Token::Name(name)) if !RESERVED.contains(&name.as_str()) => Ok(name),
            _ => fail(at, "a name is expected here, and not a reserved word"),
        }
    }

    fn list(&mut self) -> Result<Vec<Value>, ParseError> {
        self.expect("[")?;
        let mut values = Vec::new();
        if self.eat("]") {
            return Ok(values);
        }
        loop {
            let at = self.at();
            values.push(match self.take() {
                Some(Token::Literal(value)) => value,
                Some(Token::Symbol("-")) => self.negative(at)?,
                _ => return fail(at, "a list holds literals"),
            });
            if !self.eat(",") {
                self.expect("]")?;
                return Ok(values);
            }
        }
    }
}

fn one_or(mut parts: Vec<Node>, many: fn(Vec<Node>) -> Node) -> Node {
    match parts.pop() {
        Some(only) if parts.is_empty() => only,
        Some(last) => {
            parts.push(last);
            many(parts)
        }
        None => many(parts),
    }
}

impl Expression {
    /// Parses `text`.
    ///
    /// # Errors
    /// [`ParseError`] for a text longer than [`MAX_EXPRESSION_BYTES`] or outside the grammar.
    pub fn parse(text: &str) -> Result<Self, ParseError> {
        if text.len() > MAX_EXPRESSION_BYTES {
            return fail(
                MAX_EXPRESSION_BYTES,
                format!("an expression has at most {MAX_EXPRESSION_BYTES} bytes"),
            );
        }
        let mut parser = Parser {
            tokens: tokens(text)?,
            next: 0,
            end: text.len(),
            depth: 0,
        };
        let root = parser.or()?;
        if parser.peek().is_some() {
            return fail(parser.at(), "the expression should end here");
        }
        Ok(Self { root })
    }

    /// Everything the expression reads, so that a save can refuse a parameter or a task it cannot have.
    #[must_use]
    pub fn references(&self) -> Vec<&Reference> {
        let mut found = Vec::new();
        let mut open = vec![&self.root];
        while let Some(node) = open.pop() {
            match node {
                Node::Literal(_) => {}
                Node::Read(reference) => found.push(reference),
                Node::Size(a) | Node::Not(a) | Node::In(a, _) => open.push(a),
                Node::Compare(_, a, b) => open.extend([&**b, &**a]),
                Node::And(parts) | Node::Or(parts) => open.extend(parts.iter().rev()),
            }
        }
        found
    }

    /// The expression's result.
    ///
    /// # Errors
    /// [`EvalError`] for a value that is not there, types that do not fit or a result that is not a boolean.
    pub fn evaluate(&self, scope: &dyn Scope) -> Result<bool, EvalError> {
        evaluate(&self.root, scope)?
            .as_bool()
            .ok_or(EvalError::NotBool)
    }
}

fn evaluate(node: &Node, scope: &dyn Scope) -> Result<Value, EvalError> {
    Ok(match node {
        Node::Literal(value) => value.clone(),
        Node::Read(reference) => read(reference, scope)?,
        Node::Size(inner) => match evaluate(inner, scope)? {
            Value::String(s) => Value::from(s.chars().count()),
            Value::Array(a) => Value::from(a.len()),
            _ => return Err(EvalError::Types("size")),
        },
        Node::Not(inner) => match evaluate(inner, scope)? {
            Value::Bool(b) => Value::Bool(!b),
            _ => return Err(EvalError::Types("!")),
        },
        Node::Compare(op, a, b) => {
            Value::Bool(compare(*op, &evaluate(a, scope)?, &evaluate(b, scope)?)?)
        }
        Node::In(left, list) => {
            let left = evaluate(left, scope)?;
            let mut found = false;
            for item in list {
                found |= compare(Op::Eq, &left, item)?;
            }
            Value::Bool(found)
        }
        Node::And(parts) => Value::Bool(joined(parts, scope, false, "&&")?),
        Node::Or(parts) => Value::Bool(joined(parts, scope, true, "||")?),
    })
}

/// `&&` (`decides` false) and `||` (`decides` true) as CEL has them: a part that decides the result wins over an
/// error of any other part, on either side.
fn joined(
    parts: &[Node],
    scope: &dyn Scope,
    decides: bool,
    op: &'static str,
) -> Result<bool, EvalError> {
    let mut error = None;
    for part in parts {
        match evaluate(part, scope).map(|v| v.as_bool()) {
            Ok(Some(b)) if b == decides => return Ok(decides),
            Ok(Some(_)) => {}
            Ok(None) => error = error.or(Some(EvalError::Types(op))),
            Err(e) => error = error.or(Some(e)),
        }
    }
    error.map_or(Ok(!decides), Err)
}

fn read(reference: &Reference, scope: &dyn Scope) -> Result<Value, EvalError> {
    match reference {
        Reference::Parameter(name) => scope
            .parameter(name)
            .map(Value::from)
            .ok_or_else(|| EvalError::NoParameter(name.clone())),
        Reference::State(task) => scope
            .state(task)
            .map(Value::from)
            .ok_or_else(|| EvalError::NoState(task.clone())),
        Reference::Value { task, name } => {
            scope
                .value(task, name)
                .cloned()
                .ok_or_else(|| EvalError::NoValue {
                    task: task.clone(),
                    name: name.clone(),
                })
        }
    }
}

fn compare(op: Op, a: &Value, b: &Value) -> Result<bool, EvalError> {
    use std::cmp::Ordering;

    let types = || EvalError::Types(op.text());
    let order = match (a, b) {
        (Value::Number(a), Value::Number(b)) => match (a.as_i64(), b.as_i64()) {
            (Some(a), Some(b)) => Some(a.cmp(&b)),
            _ if a.is_f64() && b.is_f64() => a.as_f64().partial_cmp(&b.as_f64()),
            _ => return Err(types()),
        },
        (Value::String(a), Value::String(b)) => Some(a.cmp(b)),
        _ => None,
    };
    let equal = match (a, b) {
        (Value::Null, _) | (_, Value::Null) => Some(a.is_null() && b.is_null()),
        (Value::Bool(a), Value::Bool(b)) => Some(a == b),
        _ => order.map(|o| o == Ordering::Equal),
    };
    match op {
        Op::Eq => equal.ok_or_else(types),
        Op::Ne => equal.map(|e| !e).ok_or_else(types),
        Op::Lt => order.map(Ordering::is_lt).ok_or_else(types),
        Op::Le => order.map(Ordering::is_le).ok_or_else(types),
        Op::Gt => order.map(Ordering::is_gt).ok_or_else(types),
        Op::Ge => order.map(Ordering::is_ge).ok_or_else(types),
    }
}

#[cfg(test)]
mod tests {
    #![expect(clippy::unwrap_used, reason = "tests")]

    use std::collections::HashMap;

    use serde_json::json;

    use super::*;

    struct Run(HashMap<&'static str, Value>);

    impl Scope for Run {
        fn parameter(&self, name: &str) -> Option<&str> {
            (name == "region").then_some("eu")
        }

        fn state(&self, task: &str) -> Option<&str> {
            (task == "load").then_some("succeeded")
        }

        fn value(&self, task: &str, name: &str) -> Option<&Value> {
            (task == "load").then(|| self.0.get(name)).flatten()
        }
    }

    fn eval(text: &str) -> Result<bool, EvalError> {
        let run = Run(HashMap::from([
            ("rows", json!(12)),
            ("ratio", json!(0.5)),
            ("tags", json!(["a", "b"])),
            ("none", Value::Null),
        ]));
        Expression::parse(text).unwrap().evaluate(&run)
    }

    #[test]
    fn comparisons_read_parameters_values_and_states() {
        for text in [
            "params.region == 'eu'",
            "tasks.load.values.rows > 10 && tasks.load.values.rows <= 12",
            "tasks.load.values.ratio < 1.0",
            "tasks.load.state == \"succeeded\"",
            "size(tasks.load.values.tags) == 2",
            "size('né') == 2",
            "params.region in ['us', 'eu']",
            "tasks.load.values.none == null",
            "tasks.load.values.rows != null",
            "-3 < -2",
            "!(params.region != 'eu') || false",
        ] {
            assert_eq!(eval(text), Ok(true), "{text}");
        }
        assert_eq!(eval("params.region in []"), Ok(false));
    }

    #[test]
    fn two_types_are_not_compared() {
        for text in [
            "params.region == 1",
            "tasks.load.values.rows == 12.0",
            "tasks.load.values.rows < '13'",
            "true < false",
            "tasks.load.values.tags == null || tasks.load.values.tags == 1",
            "1 in ['1']",
        ] {
            assert!(matches!(eval(text), Err(EvalError::Types(_))), "{text}");
        }
    }

    #[test]
    fn a_deciding_side_wins_over_an_error_on_either_side() {
        assert_eq!(eval("params.missing == 'x' && false"), Ok(false));
        assert_eq!(eval("false && params.missing == 'x'"), Ok(false));
        assert_eq!(eval("params.missing == 'x' || true"), Ok(true));
        assert_eq!(
            eval("params.missing == 'x' || false"),
            Err(EvalError::NoParameter(String::from("missing")))
        );
        assert_eq!(eval("1 && true"), Err(EvalError::Types("&&")));
    }

    #[test]
    fn a_result_that_is_not_a_boolean_is_an_error() {
        assert_eq!(eval("tasks.load.values.rows"), Err(EvalError::NotBool));
        assert_eq!(
            eval("tasks.other.values.rows == 1"),
            Err(EvalError::NoValue {
                task: String::from("other"),
                name: String::from("rows")
            })
        );
    }

    #[test]
    fn text_outside_the_grammar_is_refused() {
        for text in [
            "",
            "1 < 2 < 3",
            "params.region = 'eu'",
            "params.in == 'x'",
            "tasks.load.rows",
            "now() > 0",
            "- params.region",
            "1e3 > 0",
            "1. > 0",
            "'open",
            "'''x'''",
            "'\\x41' == 'A'",
            "true false",
            "[1] == [1]",
            "99999999999999999999 > 0",
        ] {
            assert!(Expression::parse(text).is_err(), "{text:?}");
        }
    }

    #[test]
    fn length_and_nesting_are_bounded() {
        let long = format!("'{}' == ''", "a".repeat(MAX_EXPRESSION_BYTES));
        assert!(Expression::parse(&long).is_err());
        let deep = |n: usize| format!("{}true{}", "(".repeat(n), ")".repeat(n));
        assert!(Expression::parse(&deep(MAX_DEPTH)).is_ok());
        assert!(Expression::parse(&deep(MAX_DEPTH + 1)).is_err());
        assert!(Expression::parse(&"!".repeat(2000)).is_err());
    }

    #[test]
    fn references_are_reported_in_order() {
        let found = Expression::parse("size(params.a) > 0 && tasks.b.state in ['failed']").unwrap();
        assert_eq!(
            found.references(),
            [
                &Reference::Parameter(String::from("a")),
                &Reference::State(String::from("b"))
            ]
        );
    }
}
