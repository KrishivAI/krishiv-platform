// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI

//! A pending row before its submit. Its ask for its compute's start, by the runners that wait for the member
//! themselves: the MCP statement's and the table load's; a refused start ends the row, which nothing was submitted for.
//! And its owner's rights once the member serves ([`renew`]), by every runner that waited.

use krishiv_platform_store::records::denials::HIDDEN_REASON;
use krishiv_platform_store::{StoreError, rights_session};
use krishiv_platform_types::{ApiError, ErrorCode};
use uuid::Uuid;

use super::run::{gate_error, refusal_message};
use super::{
    RefusalRecord, RefusedAgain, RestsOn, RunDecision, StatementApi, internal, store_internal,
};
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

/// What a statement is submitted with after its wait.
pub(super) struct Renewed {
    /// Its session: the row's own while its owner's rights are those it was made under, else a new one.
    pub(super) session_id: Uuid,
    /// Its owner's statements may write.
    pub(super) may_write: bool,
}

/// Why a statement is not submitted after its wait.
pub(super) enum NotRenewed {
    /// Its owner may not run on the compute any more, or what the request rested on ended. The row has ended, unless it
    /// names a member.
    Refused(RefusedAgain),
    /// The rights could not be read. The row is as it was.
    Unanswered(ApiError),
}

/// What a row's owner may do now.
enum AllowedNow {
    /// It runs.
    Runs {
        /// Its statements may write.
        may_write: bool,
    },
    /// It does not.
    Refused(RefusedAgain),
}

/// Asks for the `RUN` of `owner` on the compute again, and whether what the request `rests` on still holds.
async fn allowed_now(
    api: &StatementApi,
    owner: &Owner,
    compute_id: Uuid,
    rests: &RestsOn,
    record: RefusalRecord,
) -> Result<AllowedNow, ApiError> {
    let may_write = match api.access.run_again(owner, compute_id, record).await? {
        RunDecision::Allowed { may_write } => may_write,
        RunDecision::Hidden => {
            return Ok(AllowedNow::Refused(RefusedAgain {
                answer: ApiError::not_found(),
                reason: HIDDEN_REASON,
                chain: None,
            }));
        }
        RunDecision::Denied { chain } => {
            return Ok(AllowedNow::Refused(RefusedAgain {
                answer: ApiError::permission_denied(
                    "You cannot run queries on this compute. Ask your admin for access to it.",
                    chain.clone(),
                ),
                reason: ErrorCode::PermissionDenied.as_str(),
                chain: Some(chain),
            }));
        }
    };
    if !rests.is_nothing()
        && let Some(refused) = api
            .access
            .still_rests(owner, compute_id, rests, record)
            .await?
    {
        return Ok(AllowedNow::Refused(refused));
    }
    Ok(AllowedNow::Runs { may_write })
}

/// Asks for the rights of the pending row `id`'s owner again ([`allowed_now`]), when a member serves and before the row
/// names it: a start takes minutes, and what was allowed when the statement came may not be any more. `session_id` is
/// the row's; `record` says who writes the audit record of a refusal.
pub(super) async fn renew(
    api: &StatementApi,
    owner: &Owner,
    compute_id: Uuid,
    id: Uuid,
    session_id: Uuid,
    rests: &RestsOn,
    record: RefusalRecord,
) -> Result<Renewed, NotRenewed> {
    let asked = allowed_now(api, owner, compute_id, rests, record).await;
    let refused = match asked.map_err(NotRenewed::Unanswered)? {
        AllowedNow::Runs { may_write } => {
            // After the decision, so a change between the two gives the session another mark.
            let new = rights_session::new(
                &api.store,
                owner.org_id,
                owner.workspace_id,
                owner.principal,
            )
            .await
            .map_err(|e| NotRenewed::Unanswered(store_internal(e).0))?;
            let same = rights_session::mark(new) == rights_session::mark(session_id);
            return Ok(Renewed {
                session_id: if same { session_id } else { new },
                may_write,
            });
        }
        AllowedNow::Refused(refused) => refused,
    };
    not_run(api, owner, id, NotRun::NotAllowed).await;
    Err(NotRenewed::Refused(refused))
}

enum RowEnd {
    Failed(String, &'static str),
    NotRun(NotRun),
}

/// Ends the row as one nothing was submitted for. A failed write leaves it to the housekeeping.
pub(super) async fn not_run(api: &StatementApi, owner: &Owner, id: Uuid, why: NotRun) {
    let _ = statements::not_run(&api.store, owner, id, why, api.clock.now()).await;
}

/// Ends a row that names no member with `end`. A failed write leaves it to the housekeeping.
pub(super) async fn end_unsubmitted(api: &StatementApi, owner: &Owner, id: Uuid, end: &End) {
    let now = api.clock.now();
    let _ = statements::end_pending(&api.store, owner, id, end, now, Unsubmitted::Only).await;
}

/// The answer when the compute was stopped while the row waited for it.
pub(super) fn stopped_before() -> ApiError {
    ApiError::new(
        ErrorCode::NotReady,
        "The compute was stopped before the statement was submitted: it did not run.",
    )
    .with_class(NOT_RUN, None)
}
