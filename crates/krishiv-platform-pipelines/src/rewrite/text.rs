// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! SQL text in a graph: what the platform asks of a parser, and how the names in a text are changed.
//!
//! Only the places that the parser gives are changed. The result is parsed again, and a text that then reads a table
//! nobody planned is refused.

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;

use super::Refusal;
use super::names::{Meaning, Names, TableName, quote};

/// A table read in a text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextRead {
    /// Where the name is, in bytes. For `IDENTIFIER(...)` the whole call.
    pub name: Range<usize>,
    /// Where the whole read is, without its alias: `STREAM t`, or `t VERSION AS OF 3`.
    pub whole: Range<usize>,
    /// The parts of the name, without quotes.
    pub parts: Vec<String>,
    /// Whether an alias follows.
    pub aliased: bool,
}

/// What a text reads. Names that the text itself defines, such as those of its `WITH`, are left out.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TextReads {
    /// The tables.
    pub tables: Vec<TextRead>,
    /// The table functions.
    pub functions: Vec<String>,
}

/// What a text given to `spark.sql` is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Parsed {
    /// A query that only reads.
    Query(TextReads),
    /// Anything else: a command such as `USE`, or a statement that writes, such as `INSERT` or a `WITH` before one.
    Other,
}

/// What a statement of a pipeline's SQL file defines.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Defines {
    /// A materialized view or a streaming table.
    Table,
    /// A temporary view.
    TemporaryView,
    /// A flow into a dataset that another statement defines. Its name and parts are those of the dataset, which stands
    /// after `INSERT INTO`, and not the flow's own.
    Flow,
}

/// A statement of a pipeline's SQL file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Statement {
    /// It defines a dataset or a flow.
    Definition {
        /// Where the statement is, with its semicolon, in bytes.
        span: Range<usize>,
        /// What it defines.
        defines: Defines,
        /// Where the name of the dataset is.
        name: Range<usize>,
        /// The parts of that name, without quotes.
        parts: Vec<String>,
        /// The keys of its table properties and of its `OPTIONS`; `location` where it has a `LOCATION`.
        properties: Vec<String>,
        /// What its query reads. Places count from the start of the file.
        reads: TextReads,
    },
    /// `SET key = value`.
    Set {
        /// The key, without quotes.
        key: String,
    },
    /// Anything else, by its first word.
    Other(String),
}

/// A parser of Spark's SQL. It answers for the whole text or not at all: an error is the reason, and a name that it
/// cannot tell (such as one from a positional argument) is an error too. The reason is shown to people and logged, and
/// the text may hold a secret: a reason is a fixed text, so it cannot quote it.
pub trait SqlParser: Send + Sync {
    /// The statements of a pipeline's SQL file.
    ///
    /// # Errors
    /// Why the text cannot be read.
    fn script(&self, text: &str) -> Result<Vec<Statement>, &'static str>;

    /// What a text reads, with the string values of its named arguments, or [`Parsed::Other`] where it does more.
    ///
    /// # Errors
    /// Why the text cannot be read.
    fn query(
        &self,
        text: &str,
        arguments: &BTreeMap<String, String>,
    ) -> Result<Parsed, &'static str>;

    /// What an expression reads in its subqueries.
    ///
    /// # Errors
    /// Why the text cannot be read; also where it is no expression.
    fn expression(&self, text: &str) -> Result<TextReads, &'static str>;
}

/// For an installation without a parser: every text that may read a table is refused.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoParser;

const NO_PARSER: &str = "copies cannot read SQL text yet";

impl SqlParser for NoParser {
    fn script(&self, _: &str) -> Result<Vec<Statement>, &'static str> {
        Err(NO_PARSER)
    }

    fn query(&self, _: &str, _: &BTreeMap<String, String>) -> Result<Parsed, &'static str> {
        Err(NO_PARSER)
    }

    fn expression(&self, _: &str) -> Result<TextReads, &'static str> {
        Err(NO_PARSER)
    }
}

/// Whether an expression may read a table. Each read stands after `FROM` or `TABLE`, so a text without these words
/// has none, and needs no parser.
pub(super) fn may_read(expression: &str) -> bool {
    let text = expression.to_lowercase();
    text.contains("from") || text.contains("table")
}

/// Spark puts the values of settings in place of `${...}` before it parses a text.
pub(super) fn no_variables(text: &str) -> Result<(), Refusal> {
    if text.contains("${") {
        return Err(Refusal::new("its SQL has a ${...} variable"));
    }
    Ok(())
}

/// One change of a text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Edit {
    pub(super) span: Range<usize>,
    pub(super) with: String,
}

/// `text` with `edits`, which may not touch each other.
pub(super) fn apply(text: &str, mut edits: Vec<Edit>) -> Result<String, Refusal> {
    let bad = || Refusal::new("the places of the names in its SQL are not clear");
    edits.sort_by_key(|edit| edit.span.start);
    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    for edit in edits {
        out.push_str(text.get(at..edit.span.start).ok_or_else(bad)?);
        // Also proves that the span lies in the text and does not run backwards.
        text.get(edit.span.clone()).ok_or_else(bad)?;
        out.push_str(&edit.with);
        at = edit.span.end;
    }
    out.push_str(text.get(at..).ok_or_else(bad)?);
    Ok(out)
}

/// The changes that a text's reads need, and what each read means. `local` are the names that data frames were given
/// for this text; they are no tables.
pub(super) fn edits(
    text: &str,
    reads: &TextReads,
    local: &BTreeSet<String>,
    names: &Names,
    fraction: Option<f64>,
) -> Result<(Vec<Edit>, Vec<Meaning>), Refusal> {
    if let Some(function) = reads
        .functions
        .iter()
        .find(|function| !super::shape::reads_no_table(function))
    {
        return Err(Refusal::new(format!(
            "it reads from the table function {function}"
        )));
    }
    let mut edits = Vec::new();
    let mut meanings = Vec::new();
    for read in &reads.tables {
        if is_local(read, local) {
            continue;
        }
        let meaning = names.meaning(&read.parts)?;
        let (table, sampled) = match &meaning {
            Meaning::View(_) => {
                meanings.push(meaning);
                continue;
            }
            Meaning::Copy(copy) => (copy, None),
            Meaning::Production(table) => (table, fraction),
        };
        match sampled {
            None => edits.push(Edit {
                span: read.name.clone(),
                with: table.quoted(),
            }),
            Some(fraction) => edits.push(sample(text, read, table, fraction)?),
        }
        meanings.push(meaning);
    }
    Ok((edits, meanings))
}

/// The read as a subquery that keeps a part of the rows.
fn sample(text: &str, read: &TextRead, table: &TableName, fraction: f64) -> Result<Edit, Refusal> {
    let whole = &read.whole;
    let inside = (whole.start <= read.name.start && read.name.end <= whole.end)
        .then(|| {
            Some((
                text.get(whole.start..read.name.start)?,
                text.get(read.name.end..whole.end)?,
            ))
        })
        .flatten();
    let Some((before, after)) = inside else {
        return Err(Refusal::new(
            "the places of the names in its SQL are not clear",
        ));
    };
    let alias = if read.aliased {
        String::new()
    } else {
        format!(" AS {}", quote(&table.table))
    };
    Ok(Edit {
        span: whole.clone(),
        with: format!(
            "(SELECT * FROM {before}{}{after} WHERE rand({}) < {fraction:?}D){alias}",
            table.quoted(),
            super::SAMPLE_SEED,
        ),
    })
}

fn is_local(read: &TextRead, local: &BTreeSet<String>) -> bool {
    matches!(read.parts.as_slice(), [name] if local.contains(&name.to_lowercase()))
}

/// Refuses a changed text that reads anything but what `meanings` planned.
pub(super) fn check(
    reads: &TextReads,
    local: &BTreeSet<String>,
    meanings: &[Meaning],
) -> Result<(), Refusal> {
    let mut found = BTreeSet::new();
    for read in reads.tables.iter().filter(|read| !is_local(read, local)) {
        found.insert(match read.parts.as_slice() {
            [view] => vec![view.to_lowercase()],
            parts => parts.to_vec(),
        });
    }
    let planned: BTreeSet<Vec<String>> = meanings
        .iter()
        .map(|meaning| match meaning {
            Meaning::View(name) => vec![name.clone()],
            Meaning::Copy(table) | Meaning::Production(table) => table.parts().to_vec(),
        })
        .collect();
    if found == planned {
        Ok(())
    } else {
        Err(Refusal::new(
            "its SQL reads other tables after the change than the plan says",
        ))
    }
}
