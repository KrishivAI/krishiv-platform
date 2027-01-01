// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Which engine errors say for certain that a job's statement wrote nothing, so that a retry may follow.
//!
//! The answer needs the error's class **and** the kind of statement: a class is on the list only for the kinds in which
//! it cannot come after a commit. Never SQLSTATE: every state's classes mix safe and unsafe ones. What is not on the list
//! is unknown until someone adds it here with its reason, and so is an error without a class (the engine leaves the class
//! out when its parameters are long) and every statement whose kind is not known.
//!
//! An error while rows are computed and a refusal of a right are definite for `UPDATE`, `DELETE` and `MERGE` only: the engine
//! refuses these for a table that is neither Delta nor Iceberg before it writes anything, and in those two such an error
//! comes before the commit. An `INSERT` or a creating write may have a plain file table as its target, which is changed
//! before the write is finished, and the text does not say which it is.

use super::session_mode::NOT_BY_NAME;

/// What a statement is, by its first words.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    /// A query, or a setting or temporary view of the session: it writes nothing.
    Query,
    /// One `INSERT`: in a Delta or Iceberg table one commit, its last step.
    Insert,
    /// `UPDATE`, `DELETE` or `MERGE`: one commit, its last step.
    Change,
    /// `CREATE [OR REPLACE] TABLE` or `REPLACE TABLE`: the commit comes first, the table's registration after it.
    Create,
    /// Anything else. A script and `FROM … INSERT … INSERT …` may fail after a part of them committed; what follows a
    /// `WITH` is not looked for.
    Other,
}

use Kind::{Change, Create, Insert, Query};

/// Raised before anything runs: the text is parsed and its tables, columns and types are resolved first.
const BEFORE: &[Kind] = &[Query, Insert, Change, Create];
/// Raised while rows are computed, or where a right is checked, which may be during the write.
const DURING: &[Kind] = &[Query, Change];
/// A Delta table's own classes, so the target is one.
const DELTA: &[Kind] = &[Insert, Change, Create];

/// `(class, the kinds in which it is definite)`, by the reason why.
const DEFINITE: &[(&str, &[Kind])] = &[
    // The parser.
    ("PARSE_SYNTAX_ERROR", BEFORE),
    ("PARSE_EMPTY_STATEMENT", BEFORE),
    // The analysis of columns and types.
    ("UNRESOLVED_COLUMN", BEFORE),
    ("UNRESOLVED_ROUTINE", BEFORE),
    ("DATATYPE_MISMATCH", BEFORE),
    ("AMBIGUOUS_REFERENCE", BEFORE),
    ("MISSING_AGGREGATION", BEFORE),
    ("INSERT_COLUMN_ARITY_MISMATCH", BEFORE),
    ("INCOMPATIBLE_DATA_FOR_TABLE", BEFORE),
    // The analysis too; but a creating write looks the table up again after its commit.
    ("TABLE_OR_VIEW_NOT_FOUND", &[Query, Insert, Change]),
    // A row's value, while rows are computed.
    ("DIVIDE_BY_ZERO", DURING),
    ("REMAINDER_BY_ZERO", DURING),
    ("INTERVAL_DIVIDED_BY_ZERO", DURING),
    ("ARITHMETIC_OVERFLOW", DURING),
    ("BINARY_ARITHMETIC_OVERFLOW", DURING),
    ("INTERVAL_ARITHMETIC_OVERFLOW", DURING),
    ("DATETIME_OVERFLOW", DURING),
    ("CAST_OVERFLOW", DURING),
    ("CAST_OVERFLOW_IN_TABLE_INSERT", DURING),
    ("NUMERIC_VALUE_OUT_OF_RANGE", DURING),
    ("CAST_INVALID_INPUT", DURING),
    ("CONVERSION_INVALID_INPUT", DURING),
    ("CANNOT_PARSE_TIMESTAMP", DURING),
    ("CANNOT_PARSE_DECIMAL", DURING),
    ("DATETIME_FIELD_OUT_OF_BOUNDS", DURING),
    ("INVALID_FRACTION_OF_SECOND", DURING),
    ("INVALID_ARRAY_INDEX", DURING),
    ("INVALID_ARRAY_INDEX_IN_ELEMENT_AT", DURING),
    ("INVALID_INDEX_OF_ZERO", DURING),
    ("NULL_MAP_KEY", DURING),
    // A right the principal does not have, and what the session's mode refuses (the engine's
    // `KRISHIV_SESSION_MODE_NOT_ALLOWED`, renamed here). A creating write checks the location again after its commit, and
    // an insert into files may turn a later error into this one.
    ("KRISHIV_INSUFFICIENT_PERMISSIONS", DURING),
    (NOT_BY_NAME, DURING),
    // What the engine does not support. For these kinds it says so before the first file or request of the commit; when
    // the outcome of a commit is not known it answers with another class. An insert into files may be half done.
    ("KRISHIV_UNSUPPORTED_FEATURE", DURING),
    // A Delta table refused a row while files were written, before the commit.
    ("DELTA_NOT_NULL_CONSTRAINT_VIOLATED", DELTA),
    // Raised before MERGE writes a file.
    (
        "DELTA_MULTIPLE_SOURCE_ROW_MATCHING_TARGET_ROW_IN_MERGE",
        &[Change],
    ),
    // The commit was tried and lost. The engine first looks for its own commit among the winners, so a commit whose answer
    // was lost is a success and never one of these.
    ("DELTA_CONCURRENT_APPEND", DELTA),
    ("DELTA_CONCURRENT_DELETE_READ", DELTA),
    ("DELTA_CONCURRENT_DELETE_DELETE", DELTA),
    ("DELTA_CONCURRENT_TRANSACTION", DELTA),
    ("DELTA_METADATA_CHANGED", DELTA),
    ("DELTA_PROTOCOL_CHANGED", DELTA),
    ("DELTA_MAX_COMMIT_RETRIES_EXCEEDED", DELTA),
];

/// Whether an error of `class` certainly left no row of `sql` behind.
pub(super) fn wrote_nothing(class: Option<&str>, sql: &str) -> bool {
    let Some(class) = class else { return false };
    // A subclass (`UNRESOLVED_COLUMN.WITH_SUGGESTION`) counts as its class.
    let name = class.split('.').next().unwrap_or(class);
    let kind = kind(sql);
    DEFINITE
        .iter()
        .any(|(listed, kinds)| *listed == name && kinds.contains(&kind))
}

/// The statement's kind. A text this does not know is [`Kind::Other`].
pub(super) fn kind(sql: &str) -> Kind {
    let mut rest = sql;
    let mut next = || {
        let (word, after) = word(rest)?;
        rest = after;
        Some(word.to_ascii_uppercase())
    };
    match next().as_deref() {
        Some("SELECT" | "VALUES" | "SET" | "RESET") => Kind::Query,
        Some("INSERT") => Kind::Insert,
        Some("MERGE" | "UPDATE" | "DELETE") => Kind::Change,
        Some("REPLACE") if next().as_deref() == Some("TABLE") => Kind::Create,
        Some("CREATE") => {
            let mut what = next();
            if what.as_deref() == Some("OR") && next().as_deref() == Some("REPLACE") {
                what = next();
            }
            match what.as_deref() {
                Some("TABLE") => Kind::Create,
                Some("TEMP" | "TEMPORARY") if next().as_deref() == Some("VIEW") => Kind::Query,
                _ => Kind::Other,
            }
        }
        _ => Kind::Other,
    }
}

/// The first word of `sql` after blanks and comments, and what follows it.
fn word(sql: &str) -> Option<(&str, &str)> {
    let mut rest = sql.trim_start();
    loop {
        if let Some(comment) = rest.strip_prefix("--") {
            rest = comment.split_once('\n')?.1.trim_start();
        } else if rest.starts_with("/*") {
            rest = after_comment(rest)?.trim_start();
        } else {
            break;
        }
    }
    let end = rest
        .find(|c: char| !c.is_alphanumeric() && c != '_')
        .unwrap_or(rest.len());
    (end > 0).then(|| rest.split_at(end))
}

/// What follows the block comment `text` starts with; block comments nest.
pub(super) fn after_comment(text: &str) -> Option<&str> {
    let (mut depth, mut at) = (0_u32, 0);
    loop {
        let rest = text.get(at..)?;
        if rest.starts_with("/*") {
            depth += 1;
            at += 2;
        } else if rest.starts_with("*/") {
            depth -= 1;
            at += 2;
            if depth == 0 {
                return text.get(at..);
            }
        } else {
            at += rest.chars().next()?.len_utf8();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{DEFINITE, Kind, NOT_BY_NAME, kind, wrote_nothing};

    /// One text of each kind, the unknown ones included.
    const TEXTS: [&str; 7] = [
        "SELECT 1",
        "INSERT INTO t VALUES (1)",
        "MERGE INTO t USING s ON t.a = s.a WHEN MATCHED THEN DELETE",
        "CREATE TABLE t AS SELECT 1",
        "BEGIN INSERT INTO t VALUES (1); END",
        "FROM s INSERT INTO t SELECT a INSERT INTO u SELECT a",
        "WITH x AS (SELECT 1) INSERT INTO t SELECT * FROM x",
    ];

    #[test]
    fn the_kind_is_read_after_blanks_and_comments() {
        for (text, expected) in [
            ("select 1", Kind::Query),
            ("VALUES (1)", Kind::Query),
            (
                " \n-- why\n/* a /* b */ c */ insert into t select 1",
                Kind::Insert,
            ),
            ("Update t SET a = 1", Kind::Change),
            ("DELETE FROM t", Kind::Change),
            ("MERGE INTO t USING s ON true", Kind::Change),
            ("CREATE TABLE t AS SELECT 1", Kind::Create),
            (
                "create or /* x */ replace table t as select 1",
                Kind::Create,
            ),
            ("REPLACE TABLE t AS SELECT 1", Kind::Create),
            ("SET a = 1", Kind::Query),
            ("RESET", Kind::Query),
            ("CREATE TEMPORARY VIEW v AS SELECT 1", Kind::Query),
            ("CREATE OR REPLACE TEMP VIEW v AS SELECT 1", Kind::Query),
            ("CREATE TEMPORARY TABLE t AS SELECT 1", Kind::Other),
            ("CREATE OR TABLE t", Kind::Other),
            ("CREATE VIEW v AS SELECT 1", Kind::Other),
            ("CREATE OR REPLACE VIEW v AS SELECT 1", Kind::Other),
            ("REPLACE VIEW v", Kind::Other),
            ("(SELECT 1)", Kind::Other),
            ("INSERTED", Kind::Other),
            ("INSERT_x", Kind::Other),
            ("BEGIN INSERT INTO t VALUES (1); END", Kind::Other),
            ("FROM s INSERT INTO t SELECT a", Kind::Other),
            ("-- only a comment", Kind::Other),
            ("/* never closed INSERT", Kind::Other),
            ("/* é */ INSERT INTO t SELECT 1", Kind::Insert),
            ("", Kind::Other),
        ] {
            assert_eq!(kind(text), expected, "{text}");
        }
    }

    #[test]
    fn a_lost_race_and_an_error_before_the_run_are_definite() {
        for class in [
            "DELTA_CONCURRENT_APPEND",
            "UNRESOLVED_COLUMN.WITH_SUGGESTION",
            "PARSE_SYNTAX_ERROR",
        ] {
            assert!(
                wrote_nothing(Some(class), "INSERT INTO t SELECT 1"),
                "{class}"
            );
        }
        let missing = Some("TABLE_OR_VIEW_NOT_FOUND");
        assert!(wrote_nothing(missing, "UPDATE t SET a = 1"));
        assert!(!wrote_nothing(missing, "CREATE TABLE t AS SELECT 1"));
        assert!(
            !wrote_nothing(Some("UNRESOLVED_COLUMNS"), "SELECT 1"),
            "another class"
        );
    }

    /// What must never be taken for "nothing was written", whatever the statement.
    #[test]
    fn the_never_list_is_refused_for_every_kind() {
        for class in [
            "UNSUPPORTED_FEATURE.X",
            "DELTA_INVALID_PROTOCOL_VERSION",
            "UNABLE_TO_ACQUIRE_MEMORY",
            "INTERNAL_ERROR",
            "FAILED_READ_FILE.NO_HINT",
            "OPERATION_CANCELED",
            "KRISHIV_ICEBERG_COMMIT_CONFLICT",
            "KRISHIV_ICEBERG_COMMIT_FAILED",
            "KRISHIV_ICEBERG_COMMIT_STATE_UNKNOWN",
            "KRISHIV_CONCURRENT_COMMIT",
            "KRISHIV_IDEMPOTENCY_KEY_REUSED",
            "KRISHIV_SERVER_DRAINING",
            "INVALID_HANDLE.OPERATION_ABANDONED",
            "INVALID_HANDLE.OPERATION_NOT_FOUND",
            "INVALID_HANDLE.OPERATION_ALREADY_EXISTS",
            "INVALID_PARAMETER_VALUE",
            "MALFORMED_RECORD_IN_PARSING",
            "SCHEMA_NOT_FOUND",
            "USER_RAISED_EXCEPTION",
        ] {
            for text in TEXTS {
                assert!(!wrote_nothing(Some(class), text), "{class}: {text}");
            }
        }
    }

    /// The target may be a plain file table, which changes before the write is finished.
    #[test]
    fn an_error_during_the_write_is_definite_only_where_the_table_has_commits() {
        for class in [
            "DIVIDE_BY_ZERO",
            "KRISHIV_INSUFFICIENT_PERMISSIONS",
            NOT_BY_NAME,
            "KRISHIV_UNSUPPORTED_FEATURE",
        ] {
            for text in TEXTS {
                let expected = matches!(kind(text), Kind::Query | Kind::Change);
                assert_eq!(
                    wrote_nothing(Some(class), text),
                    expected,
                    "{class}: {text}"
                );
            }
        }
    }

    #[test]
    fn no_class_and_no_known_kind_are_never_definite() {
        for text in TEXTS {
            assert!(!wrote_nothing(None, text), "{text}");
        }
        for text in TEXTS.iter().filter(|t| kind(t) == Kind::Other) {
            for (class, _) in DEFINITE {
                assert!(!wrote_nothing(Some(class), text), "{class}: {text}");
            }
        }
    }
}
