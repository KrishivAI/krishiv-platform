// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Starting statements for a caller from a module that has no engine: the trait a dashboard's run goes through. The
//! module that reaches the engines answers it, and `platformd` gives the one to the other, so neither crate depends on
//! the other.

use std::fmt;
use std::future::Future;
use std::pin::Pin;

use krishiv_platform_types::{ApiError, Parameters, StatementId};
use uuid::Uuid;

use crate::Caller;
use crate::audited::Recorder;

/// One statement to start. Its `Debug` leaves the text out.
#[derive(Clone, PartialEq)]
pub struct StartStatement {
    /// The text; it reads a named parameter as `:name`, a positional one as `?`.
    pub text: String,
    /// The values bound beside the text, checked: by name (the text need not read them all) or by position.
    pub parameters: Parameters,
}

impl fmt::Debug for StartStatement {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StartStatement")
            .field("text_len", &self.text.len())
            .field("parameters", &self.parameters)
            .finish()
    }
}

/// Statements for one compute.
#[derive(Debug, Clone)]
pub struct StartStatements<'a> {
    /// The workspace.
    pub workspace_id: Uuid,
    /// The compute's name; the workspace's default compute when absent.
    pub compute: Option<&'a str>,
    /// Only on a compute that takes statements now: a stopped one is not started, and each statement is refused.
    pub only_running: bool,
    /// What a refusal's audit record takes from the request.
    pub recorder: &'a Recorder,
    /// The statements.
    pub statements: Vec<StartStatement>,
}

/// What became of each statement, in order: its id, or why it did not start.
pub type Started = Vec<Result<StatementId, ApiError>>;

/// The future [`StatementStarts::start`] answers with.
pub type StartFuture<'a> = Pin<Box<dyn Future<Output = Result<Started, ApiError>> + Send + 'a>>;

/// Starts statements as their caller.
pub trait StatementStarts: Send + Sync + 'static {
    /// Starts each statement as `caller`, who reads the state and the rows by its id as of any statement of theirs.
    /// It does not wait for one to end, nor for a stopped compute to start. The caller's `RUN` on the compute is
    /// decided once for all: without it, or when the compute is absent or hidden, the whole call is refused and nothing
    /// starts. So is it on a failure of the platform, which may come after some have started.
    fn start<'a>(&'a self, caller: &'a Caller, request: StartStatements<'a>) -> StartFuture<'a>;
}
