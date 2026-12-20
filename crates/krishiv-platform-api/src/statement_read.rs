// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Running one statement to its rows for a module that has no engine: the trait an alert's evaluation goes through.
//! As with [`StatementStarts`](crate::statement_start::StatementStarts), the module that reaches the engines answers
//! it and `platformd` gives the one to the other.

use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

use krishiv_platform_types::{ApiError, StatementId};
use serde_json::Value;
use uuid::Uuid;

use crate::Caller;
use crate::audited::Recorder;
use crate::statement_start::StartStatement;

/// One statement to run and read.
#[derive(Debug, Clone)]
pub struct ReadStatement<'a> {
    /// The workspace.
    pub workspace_id: Uuid,
    /// The compute's name; the workspace's default compute when absent.
    pub compute: Option<&'a str>,
    /// What a refusal's audit record takes from the request.
    pub recorder: &'a Recorder,
    /// The statement.
    pub statement: StartStatement,
    /// How long it has, a compute's start included. Past it the statement is cancelled.
    pub within: Duration,
}

/// The rows read. Their `Debug` gives counts only.
#[derive(Clone, PartialEq)]
pub struct ReadRows {
    /// The columns' names, in order.
    pub columns: Vec<String>,
    /// The rows from the first, as a page of the result route shows them.
    pub rows: Vec<Vec<Value>>,
    /// Whether they are the whole result. Reading stops at about the result route's page limits.
    pub whole: bool,
}

impl fmt::Debug for ReadRows {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ReadRows")
            .field("columns", &self.columns.len())
            .field("rows", &self.rows.len())
            .field("whole", &self.whole)
            .finish()
    }
}

/// How the statement went.
#[derive(Debug, Clone, PartialEq)]
pub enum ReadOutcome {
    /// It succeeded, and these are its rows.
    Rows(ReadRows),
    /// It failed, was cancelled by someone, or has a result that is not shown: the class only, because an engine's
    /// message can quote a value.
    Failed {
        /// The error class.
        class: String,
    },
    /// It had not ended in time and was cancelled.
    TimedOut,
}

/// The statement, and how it went.
#[derive(Debug, Clone, PartialEq)]
pub struct ReadAnswer {
    /// Its id: the caller reads its state as of any statement of theirs.
    pub statement_id: StatementId,
    /// How it went.
    pub outcome: ReadOutcome,
}

/// The future [`StatementReads::read`] answers with.
pub type ReadFuture<'a> = Pin<Box<dyn Future<Output = Result<ReadAnswer, ApiError>> + Send + 'a>>;

/// Runs statements that only read, as their caller, and answers their rows.
pub trait StatementReads: Send + Sync + 'static {
    /// Runs the statement as `caller` and waits for its rows. It is started as one that only reads, whatever the
    /// caller may write. An error is a refusal before it ran (no `RUN` on the compute, a compute that is stopped) or a
    /// failure of the platform; what the engine says of the statement is a [`ReadOutcome`]. A caller that drops the
    /// future leaves the statement running.
    fn read<'a>(&'a self, caller: &'a Caller, request: ReadStatement<'a>) -> ReadFuture<'a>;
}

#[cfg(test)]
mod tests {
    use krishiv_platform_types::{ParamValue, Parameters};
    use serde_json::json;

    use super::{ReadRows, StartStatement};

    #[test]
    fn debug_shows_counts_and_never_a_statements_text_or_values() {
        let statement = StartStatement {
            text: "SELECT 'secret-text-4417'".to_owned(),
            parameters: Parameters::Named(vec![(
                "who".to_owned(),
                ParamValue::String("secret-value-8820".to_owned()),
            )]),
        };
        let shown = format!("{statement:?}");
        assert!(shown.contains("text_len: 25"), "{shown}");
        assert!(!shown.contains("secret-text-4417"), "{shown}");
        assert!(!shown.contains("secret-value-8820"), "{shown}");

        let rows = ReadRows {
            columns: vec!["n".to_owned(), "secret-column".to_owned()],
            rows: vec![vec![json!("secret-cell-1093"), json!(1)]],
            whole: true,
        };
        let shown = format!("{rows:?}");
        assert_eq!(shown, "ReadRows { columns: 2, rows: 1, whole: true }");
    }
}
