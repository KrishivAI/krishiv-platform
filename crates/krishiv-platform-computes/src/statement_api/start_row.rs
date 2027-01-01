// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI

//! A pending row's ask for its compute's start, by the runners that wait for the member themselves: the MCP
//! statement's and the table load's. A refused start ends the row, which nothing was submitted for.

use krishiv_platform_store::StoreError;
use krishiv_platform_types::{ApiError, ErrorCode};
use uuid::Uuid;

use super::lost;
use super::run::{gate_error, refusal_message};
use super::{StatementApi, internal};
use crate::claims::ComputeKey;
use crate::start::{AskError, AskedStart, Outside, STOPPED};
use crate::statements::{self, End, ErrorDetail, NOT_RUN, NotRun, Owner, Unsubmitted};

/// Why the compute was not asked to start.
pub(super) enum NotAsked {
    /// The answer of a start that is refused.
    Refused(ApiError),
    /// The database.
    Store(StoreError),
}

/// Asks for the start of `compute` for the pending row `id`; on a refusal the row ends.
pub(super) async fn ask_start(
    api: &StatementApi,
    owner: &Owner,
    compute: &ComputeKey,
    id: Uuid,
    outside: &Outside,
) -> Result<(), NotAsked> {
    let asked = statements::start_for_statement(&api.store, compute, outside, &api.admission).await;
    let (end, why) = match asked {
        Ok(_) => return Ok(()),
        Err(AskError::Refused(refusal)) => (
            RowEnd::Failed(refusal.error_class().to_owned(), refusal_message(refusal)),
            NotAsked::Refused(gate_error(refusal)),
        ),
        Err(AskError::Quota(over)) => (
            RowEnd::Failed(
                crate::quota::KRISHIV_COMPUTE_QUOTA_EXCEEDED.to_owned(),
                "the organization's vCPU quota is full: it did not run and is safe to run again",
            ),
            NotAsked::Refused(over.error()),
        ),
        Err(AskError::Full(full)) => {
            full.count(&api.metrics, AskedStart::Statement.class());
            (
                RowEnd::NotRun(NotRun::QueueFull),
                NotAsked::Refused(full.statement_error()),
            )
        }
        Err(AskError::NotFound) => (
            RowEnd::NotRun(NotRun::NoMember),
            NotAsked::Refused(ApiError::not_found()),
        ),
        Err(AskError::NotRunning) => (
            RowEnd::NotRun(NotRun::NoMember),
            NotAsked::Refused(internal(STOPPED).0),
        ),
        Err(AskError::Store(e)) => (RowEnd::NotRun(NotRun::NoMember), NotAsked::Store(e)),
    };
    match end {
        RowEnd::Failed(class, message) => {
            let error = Some(ErrorDetail::Platform(message));
            end_unsubmitted(api, owner, id, &End::Failed { class, error }).await;
        }
        RowEnd::NotRun(why) => not_run(api, owner, id, why).await,
    }
    Err(why)
}

enum RowEnd {
    Failed(String, &'static str),
    NotRun(NotRun),
}

/// Ends the row as one nothing was submitted for. A failed write leaves it to the housekeeping.
pub(super) async fn not_run(api: &StatementApi, owner: &Owner, id: Uuid, why: NotRun) {
    let saved = statements::not_run(&api.store, owner, id, why, api.clock.now()).await;
    lost::unless_saved(id, saved);
}

/// Ends a row that names no member with `end`. A failed write leaves it to the housekeeping.
pub(super) async fn end_unsubmitted(api: &StatementApi, owner: &Owner, id: Uuid, end: &End) {
    let now = api.clock.now();
    let saved = statements::end_pending(&api.store, owner, id, end, now, Unsubmitted::Only).await;
    lost::unless_saved(id, saved);
}

/// The answer when the compute was stopped while the row waited for it.
pub(super) fn stopped_before() -> ApiError {
    ApiError::new(
        ErrorCode::NotReady,
        "The compute was stopped before the statement was submitted: it did not run.",
    )
    .with_class(NOT_RUN, None)
}
