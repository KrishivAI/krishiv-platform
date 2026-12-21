// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What an item may hold. Every problem of one request is answered at once, each with its field.
//!
//! Whether a column exists is not checked: a table's columns can change after the item is written.

use krishiv_platform_agent::api::{ColumnsOf, ContextDocument, WriteContextItem};
use krishiv_platform_types::{ApiError, FieldProblem, PlatformId};
use uuid::Uuid;

use crate::names::name_key;

const MAX_NAME: usize = 200;
const MAX_SOURCE: usize = 300;
const MAX_DEFINITION: usize = 4_000;
const MAX_SYNONYMS: usize = 50;
const MAX_ROLE: usize = 200;
const MAX_COLUMNS: usize = 32;
const MAX_COLUMN_NAME: usize = 255;
const MAX_QUESTION: usize = 1_000;
const MAX_SQL: usize = 20_000;
const MAX_TABLES: usize = 100;

/// An item that may be stored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Checked {
    /// The name, without spaces around it.
    pub name: String,
    /// The name's key.
    pub name_key: String,
    /// The stored kind.
    pub kind: &'static str,
    /// The document as JSON text.
    pub document: String,
    /// Where it comes from.
    pub source: String,
    /// The tables that it names, sorted.
    pub tables: Vec<Uuid>,
    /// Whether it is published.
    pub published: bool,
}

/// The stored name of the document's kind.
#[must_use]
pub const fn kind_of(document: &ContextDocument) -> &'static str {
    match document {
        ContextDocument::Term { .. } => "term",
        ContextDocument::Relationship { .. } => "relationship",
        ContextDocument::VerifiedQuery { .. } => "verified_query",
    }
}

/// The item as it is stored.
///
/// # Errors
/// `400` with every field that is wrong.
pub fn checked(item: WriteContextItem) -> Result<Checked, ApiError> {
    let mut problems = Problems(Vec::new());
    let name = item.name.trim().to_owned();
    problems.line("name", &name, MAX_NAME);
    let source = item.source.trim().to_owned();
    problems.line("source", &source, MAX_SOURCE);
    match &item.document {
        ContextDocument::Term {
            definition,
            synonyms,
        } => {
            problems.text("document.definition", definition, MAX_DEFINITION);
            if synonyms.len() > MAX_SYNONYMS {
                problems.add(
                    "document.synonyms",
                    format!("at most {MAX_SYNONYMS} synonyms"),
                );
            }
            for (i, synonym) in synonyms.iter().take(MAX_SYNONYMS).enumerate() {
                problems.line(&format!("document.synonyms[{i}]"), synonym, MAX_NAME);
            }
        }
        ContextDocument::Relationship { from, to, role } => {
            problems.columns("document.from.columns", from);
            problems.columns("document.to.columns", to);
            if from.columns.len() != to.columns.len() {
                problems.add(
                    "document.to.columns",
                    "name as many columns as `from` does".to_owned(),
                );
            }
            problems.line("document.role", role, MAX_ROLE);
        }
        ContextDocument::VerifiedQuery { question, sql } => {
            problems.text("document.question", question, MAX_QUESTION);
            problems.text("document.sql", sql, MAX_SQL);
        }
    }
    let tables = match item.document.tables(item.tables) {
        Ok(tables) => {
            if tables.len() > MAX_TABLES {
                problems.add("tables", format!("at most {MAX_TABLES} tables"));
            }
            tables.iter().map(PlatformId::as_uuid).collect()
        }
        Err(e) => {
            problems.add("tables", e.to_string());
            Vec::new()
        }
    };
    if !problems.0.is_empty() {
        return Err(ApiError::invalid_fields(
            "The context item is not valid.",
            problems.0,
        ));
    }
    Ok(Checked {
        name_key: name_key(&name),
        name,
        kind: kind_of(&item.document),
        document: serde_json::to_string(&item.document)
            .map_err(|_| super::internal("a context document has no JSON form".into()))?,
        source,
        tables,
        published: item.published,
    })
}

struct Problems(Vec<FieldProblem>);

impl Problems {
    fn add(&mut self, field: &str, problem: String) {
        self.0.push(FieldProblem {
            field: field.to_owned(),
            problem,
        });
    }

    /// One line: 1 to `max` characters, none of them a control character.
    fn line(&mut self, field: &str, text: &str, max: usize) {
        self.bounded(field, text, max, char::is_control);
    }

    /// A text that may have line breaks and tabs.
    fn text(&mut self, field: &str, text: &str, max: usize) {
        self.bounded(field, text, max, |c| {
            c.is_control() && !matches!(c, '\n' | '\r' | '\t')
        });
    }

    fn bounded(&mut self, field: &str, text: &str, max: usize, refused: impl Fn(char) -> bool) {
        if text.trim().is_empty() {
            self.add(field, "must not be empty".to_owned());
        } else if text.chars().count() > max {
            self.add(field, format!("at most {max} characters"));
        } else if text.chars().any(refused) {
            self.add(field, "must not hold control characters".to_owned());
        }
    }

    fn columns(&mut self, field: &str, side: &ColumnsOf) {
        if side.columns.is_empty() || side.columns.len() > MAX_COLUMNS {
            self.add(field, format!("1 to {MAX_COLUMNS} columns"));
        }
        for (i, column) in side.columns.iter().take(MAX_COLUMNS).enumerate() {
            self.line(&format!("{field}[{i}]"), column, MAX_COLUMN_NAME);
        }
    }
}

#[cfg(test)]
mod tests {
    use krishiv_platform_types::{ErrorDetails, SupportId, TableId};

    use super::*;

    fn item(document: ContextDocument, tables: Vec<TableId>) -> WriteContextItem {
        WriteContextItem {
            name: "  Net Revenue ".into(),
            document,
            source: "finance handbook".into(),
            tables,
            published: true,
        }
    }

    fn term(definition: &str) -> ContextDocument {
        ContextDocument::Term {
            definition: definition.into(),
            synonyms: vec!["turnover".into()],
        }
    }

    /// The fields that a refusal names.
    fn fields(item: WriteContextItem) -> Vec<String> {
        let Err(error) = checked(item) else {
            return Vec::new();
        };
        let support =
            SupportId::from_bytes([0x11; 16]).unwrap_or_else(|_| unreachable!("not zero"));
        match error.into_envelope(support).error.details {
            Some(ErrorDetails::Fields(problems)) => problems.into_iter().map(|p| p.field).collect(),
            _ => Vec::new(),
        }
    }

    #[test]
    fn a_term_is_stored_by_its_trimmed_name_and_key() {
        let stored = checked(item(term("Revenue\nless returns."), vec![]));
        assert!(
            matches!(&stored, Ok(c) if c.name == "Net Revenue" && c.name_key == "net revenue"
                && c.kind == "term" && c.published && c.tables.is_empty()),
            "{stored:?}"
        );
    }

    #[test]
    fn every_problem_is_named_at_once() {
        let mut bad = item(term("a\u{0}b"), vec![]);
        bad.name = " ".into();
        bad.source = "x".repeat(MAX_SOURCE + 1);
        assert_eq!(fields(bad), ["name", "source", "document.definition"]);
    }

    #[test]
    fn a_relationship_joins_as_many_columns_on_both_sides() {
        let side = |n, columns: &[&str]| ColumnsOf {
            table: TableId::from_uuid(Uuid::from_u128(n)),
            columns: columns.iter().map(|&c| c.to_owned()).collect(),
        };
        let join = |from, to| {
            item(
                ContextDocument::Relationship {
                    from,
                    to,
                    role: "the day the order shipped".into(),
                },
                vec![],
            )
        };
        let good = checked(join(side(2, &["day"]), side(1, &["date"])));
        assert!(
            matches!(&good, Ok(c) if c.tables == [Uuid::from_u128(1), Uuid::from_u128(2)]),
            "{good:?}"
        );
        assert_eq!(
            fields(join(side(2, &["day", "hour"]), side(1, &["date"]))),
            ["document.to.columns"]
        );
        assert_eq!(
            fields(join(side(2, &[]), side(1, &[]))),
            ["document.from.columns", "document.to.columns"]
        );
    }

    #[test]
    fn a_verified_query_without_tables_is_refused() {
        let query = ContextDocument::VerifiedQuery {
            question: "How many?".into(),
            sql: "SELECT 1".into(),
        };
        assert_eq!(fields(item(query, vec![])), ["tables"]);
    }
}
