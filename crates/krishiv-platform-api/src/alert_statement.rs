// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The statement of an alert's own evaluation, for a module that has no engine: the module that reaches the engines
//! answers [`AlertStatements`] and `platformd` gives it to the alerts' evaluator.
//!
//! No caller is behind such a statement: it runs as the alert's run-as principal. The evaluator asks
//! [`RunAs::still`](crate::run_as::RunAs::still) in the transaction that inserts it, and is the only code that makes an
//! [`AlertStatement`].

use std::fmt;
use std::future::Future;
use std::pin::Pin;

use krishiv_platform_store::{StoreError, TenantTx};
use krishiv_platform_types::StatementId;
use uuid::Uuid;

use crate::statement_read::ReadRows;
use crate::statement_start::StartStatement;

/// The future of an [`AlertStatements`] call.
pub type AlertStatementFuture<'a, T> =
    Pin<Box<dyn Future<Output = Result<T, StoreError>> + Send + 'a>>;

/// One statement to run for an alert.
#[derive(Debug, Clone, PartialEq)]
pub struct AlertStatement {
    /// The statement's id, which the alert's claim holds too.
    pub id: StatementId,
    /// The organization.
    pub org_id: Uuid,
    /// The workspace.
    pub workspace_id: Uuid,
    /// The principal it runs as.
    pub principal: Uuid,
    /// The compute it runs on.
    pub compute: Uuid,
    /// The statement.
    pub statement: StartStatement,
}

/// How far a statement is.
#[derive(Debug, Clone, PartialEq)]
pub enum Progress {
    /// It has not ended.
    Running,
    /// It succeeded, and these are its rows.
    Rows(ReadRows),
    /// It failed, was cancelled, has a result that cannot be read, or is not known: the class only, because an
    /// engine's message can quote a value.
    Failed {
        /// The error class.
        class: String,
    },
}

/// Runs the alerts' statements. A statement's row is what lasts: none of these waits for a statement to end, and the
/// evaluator asks again later, possibly from another process.
pub trait AlertStatements: fmt::Debug + Send + Sync + 'static {
    /// The workspace's live compute of this name, or its default compute. `None` when there is no such compute.
    fn compute<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        workspace_id: Uuid,
        name: Option<&'a str>,
    ) -> AlertStatementFuture<'a, Option<Uuid>>;

    /// Writes the statement's row in the caller's transaction, as one that only reads, with the origin `alert`. It
    /// asks no right: the caller has asked the run-as question in this transaction.
    fn insert<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        statement: &'a AlertStatement,
    ) -> AlertStatementFuture<'a, ()>;

    /// Starts an inserted statement once its transaction has committed, its compute first when that is stopped.
    /// It returns at once; a failure ends the statement's row.
    fn submit(&self, statement: AlertStatement);

    /// How far the statement is, within a few seconds.
    ///
    /// # Errors
    /// The database's, and an engine that does not answer in time: nothing is known, so the caller asks again.
    fn look(
        &self,
        org_id: Uuid,
        workspace_id: Uuid,
        id: StatementId,
    ) -> AlertStatementFuture<'_, Progress>;

    /// Cancels the statement. Safe to repeat, and no error for one that has ended.
    fn cancel(
        &self,
        org_id: Uuid,
        workspace_id: Uuid,
        id: StatementId,
    ) -> AlertStatementFuture<'_, ()>;

    /// Frees what an ended statement holds on its compute, once nobody will look at it again: its rows are gone. It
    /// returns at once, and does nothing for a statement that has not ended. Best effort: a session it does not
    /// free goes when the row expires or, once the engine was asked, when the engine frees it as idle.
    fn release(&self, org_id: Uuid, workspace_id: Uuid, id: StatementId);
}
