// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! [`StatementStarts`] and [`StatementReads`] over the statement routes' own path: the same decision, rows, start gate and submit, so a
//! statement another module starts is read, cancelled and listed as one its caller ran.

use std::io;
use std::time::Duration;

use krishiv_platform_api::audited::Recorder;
use krishiv_platform_api::statement_read::{
    ReadAnswer, ReadFuture, ReadOutcome, ReadRows, ReadStatement, StatementReads,
};
use krishiv_platform_api::statement_start::{
    StartFuture, StartStatements, Started, StatementStarts,
};
use krishiv_platform_api::{Caller, HttpError, trace};
use krishiv_platform_types::log::Cause;
use krishiv_platform_types::{ApiError, ErrorCode, PlatformId, StatementId};
use tokio::time::Instant;
use uuid::Uuid;

use super::engine::CONSOLE_PAGE;
use super::read::{Cancels, cancel_one, follow, not_succeeded, page_of};
use super::run::{Allowed, NewRun, allowed, begin};
use super::{StatementApi, internal};
use crate::home::DEFAULT_COMPUTE;
use crate::statements::{Owner, Statement, StatementState};

/// The class of a run on a compute the caller does not see, or that is not there.
pub const KRISHIV_COMPUTE_NOT_FOUND: &str = "KRISHIV_COMPUTE_NOT_FOUND";

/// How long one look at a statement that runs waits for its end.
const FOLLOW_FOR: Duration = Duration::from_secs(5);

/// How long an answer that timed out waits for its statement's cancel, which goes on after it.
const CANCEL_WAIT: Duration = Duration::from_secs(3);

/// Counts the bytes written to it.
struct Counted(u64);

impl io::Write for Counted {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0 = self.0.saturating_add(bytes.len() as u64);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// What a read that met `error` answers: a class is the statement's end, anything else the platform's failure.
fn failed(error: HttpError) -> Result<ReadOutcome, ApiError> {
    match error.0.class() {
        Some(class) => Ok(ReadOutcome::Failed {
            class: class.to_owned(),
        }),
        None => Err(error.0),
    }
}

impl StatementApi {
    /// The compute a module's statement runs on, once the caller's `RUN` on it is decided.
    async fn compute_for(
        &self,
        caller: &Caller,
        recorder: &Recorder,
        workspace_id: Uuid,
        name: Option<&str>,
    ) -> Result<Allowed, ApiError> {
        let name = name.unwrap_or(DEFAULT_COMPUTE);
        allowed(self, caller, recorder, workspace_id, name)
            .await
            .map_err(|e| match e.0.code() {
                // The route that asks has a path of its own: its `404` must say what was not found.
                ErrorCode::NotFound => ApiError::new(
                    ErrorCode::NotFound,
                    format!("There is no compute `{name}` in this workspace that you can see."),
                )
                .with_class(KRISHIV_COMPUTE_NOT_FOUND, None),
                _ => e.0,
            })
    }

    async fn read_one(
        &self,
        caller: &Caller,
        request: ReadStatement<'_>,
    ) -> Result<ReadAnswer, ApiError> {
        let deadline = Instant::now() + request.within;
        let compute = self
            .compute_for(
                caller,
                request.recorder,
                request.workspace_id,
                request.compute,
            )
            .await?;
        let run = NewRun {
            key: Uuid::new_v4().to_string(),
            request_hash: [0; 32],
            text: request.statement.text,
            catalog: None,
            schema: None,
            parameters: request.statement.parameters,
            query_tag: None,
            only_reads: true,
            notebook_session: None,
            only_running: false,
        };
        let row = begin(self, &compute, run).await.map_err(|e| e.0)?;
        let (owner, id) = (compute.owner, row.id);
        // The cancel past the deadline is the caller's, and its audit record names them.
        let recorder = request.recorder.clone().by(*caller);
        let outcome = match tokio::time::timeout_at(deadline, self.rows_of(&owner, row)).await {
            Ok(Ok(rows)) => ReadOutcome::Rows(rows),
            Ok(Err(e)) => failed(e)?,
            Err(_) => {
                let api = self.clone();
                // Detached: an engine slow to answer the cancel does not hold the answer, and a caller gone does not
                // stop the cancel.
                let cancel = tokio::spawn(trace::carry(async move {
                    if let Err(e) = cancel_one(&api, &owner, id, &recorder, Cancels::Any).await {
                        let cause = Cause::new("statement ")
                            .plain(&id.to_string())
                            .words(": ")
                            .plain(e.0.code().as_str());
                        tracing::warn!(cause = %cause, "a statement past its time was not cancelled");
                    }
                }));
                // Past the wait, or when the task failed, there is nothing more to say to the caller.
                drop(tokio::time::timeout(CANCEL_WAIT, cancel).await);
                ReadOutcome::TimedOut
            }
        };
        Ok(ReadAnswer {
            statement_id: StatementId::from_uuid(id),
            outcome,
        })
    }

    /// The statement's first rows, once it has succeeded. It waits as long as the statement runs.
    async fn rows_of(&self, owner: &Owner, mut row: Statement) -> Result<ReadRows, HttpError> {
        while matches!(row.state, StatementState::Pending | StatementState::Running) {
            (row, _) = follow(self, owner, row, FOLLOW_FOR).await?;
            // `follow` comes back early from an engine that does not answer.
            if row.state == StatementState::Running {
                tokio::time::sleep(self.row_poll).await;
            }
        }
        if row.state != StatementState::Succeeded {
            return Err(not_succeeded(&row));
        }
        self.first_rows(owner, &row).await
    }

    /// The first rows of a statement that succeeded.
    pub(super) async fn first_rows(
        &self,
        owner: &Owner,
        row: &Statement,
    ) -> Result<ReadRows, HttpError> {
        let (id, origin) = (row.id, &row.origin);
        let mut page = page_of(self, owner, id, origin, None).await?;
        let columns = page.columns.into_iter().map(|c| c.name).collect();
        let (mut rows, mut bytes) = (Vec::new(), Counted(0));
        // A page can end before its limits, with a next one, when its rows come slowly.
        let whole = loop {
            serde_json::to_writer(&mut bytes, &page.rows)
                .map_err(|_| internal("a result's rows are not JSON"))?;
            rows.append(&mut page.rows);
            let Some(next) = page.next_page_token else {
                break true;
            };
            let full = u32::try_from(rows.len()).map_or(true, |n| n >= CONSOLE_PAGE.rows);
            if full || bytes.0 >= CONSOLE_PAGE.bytes {
                break false;
            }
            page = page_of(self, owner, id, origin, Some(next)).await?;
        };
        Ok(ReadRows {
            columns,
            rows,
            whole,
        })
    }

    async fn start_all(
        &self,
        caller: &Caller,
        request: StartStatements<'_>,
    ) -> Result<Started, ApiError> {
        let compute = self
            .compute_for(
                caller,
                request.recorder,
                request.workspace_id,
                request.compute,
            )
            .await?;
        let mut started = Started::with_capacity(request.statements.len());
        for statement in request.statements {
            // The key is the row's own: a repeat of the whole call is the calling route's to answer.
            let run = NewRun {
                key: Uuid::new_v4().to_string(),
                request_hash: [0; 32],
                text: statement.text,
                catalog: None,
                schema: None,
                parameters: statement.parameters,
                query_tag: None,
                // Another module (a dashboard, a notebook's shared cell) may run SQL that someone else wrote, with
                // the caller's rights: it only reads, so a reader is never made to write. A caller that must write
                // gets an argument of its own, never this default.
                only_reads: true,
                notebook_session: None,
                only_running: request.only_running,
            };
            match begin(self, &compute, run).await {
                Ok(row) => started.push(Ok(StatementId::from_uuid(row.id))),
                // The platform's own failure is the call's, so its cause is logged.
                Err(e) if e.0.code() == ErrorCode::Internal => return Err(e.0),
                Err(e) => started.push(Err(e.0)),
            }
        }
        Ok(started)
    }
}

impl StatementStarts for StatementApi {
    fn start<'a>(&'a self, caller: &'a Caller, request: StartStatements<'a>) -> StartFuture<'a> {
        Box::pin(self.start_all(caller, request))
    }
}

impl StatementReads for StatementApi {
    fn read<'a>(&'a self, caller: &'a Caller, request: ReadStatement<'a>) -> ReadFuture<'a> {
        Box::pin(self.read_one(caller, request))
    }
}
