// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI

//! Cancelling statements and recording how that went.

use super::super::engine::StatementEngine;
use super::*;

pub(in crate::statement_api) async fn begin(
    api: &StatementApi,
    owner: &Owner,
) -> Result<TenantTx, HttpError> {
    api.store
        .workspace(owner.org_id, owner.workspace_id)
        .await
        .map_err(store_internal)
}

/// The audit record of the cancel of the statement `row`.
async fn record_cancel(
    recorder: &Recorder,
    tx: &mut TenantTx,
    row: &Statement,
) -> Result<(), HttpError> {
    let (id, compute) = (
        StatementId::from_uuid(row.id).to_string(),
        ComputeId::from_uuid(row.compute_id).to_string(),
    );
    recorder
        .record(tx, &super::CANCEL, &cancelled(&id, &compute))
        .await
}

/// The audit record of a cancel of the statement `row` that failed with `error`, and the answer: `error`.
async fn record_failed_cancel(
    api: &StatementApi,
    owner: &Owner,
    recorder: &Recorder,
    row: &Statement,
    error: HttpError,
) -> HttpError {
    let (id, compute) = (
        StatementId::from_uuid(row.id).to_string(),
        ComputeId::from_uuid(row.compute_id).to_string(),
    );
    let attempt = match begin(api, owner).await {
        Ok(tx) => Attempt::begin(tx).await,
        Err(e) => Err(e),
    };
    let Ok(attempt) = attempt else {
        return error;
    };
    let on = cancelled(&id, &compute);
    attempt.failed(recorder, &super::CANCEL, &on, error).await
}

/// What a record of a cancel names.
const fn cancelled<'a>(id: &'a str, compute: &'a str) -> Changed<'a> {
    Changed {
        table: RecordTable::Workspace,
        object: Object {
            kind: StatementId::KIND.name,
            id: Some(id),
            name: None,
        },
        changes: &[],
        details: &[],
        compute_id: Some(compute),
    }
}

/// `POST /api/v1/w/{ws}/statements/{statement}:cancel`: an ended statement answers as it is (a repeat answers
/// the stored outcome); a `pending` one that names no member was never submitted and ends `cancelled` at once;
/// otherwise the engine's cancel, answered once the engine has it. A cancel that took effect leaves its audit record
/// in the transaction that ends the row; one that found the statement ended changed nothing and leaves none. One of an
/// expired statement (`410`) or that the compute did not answer (`503`) leaves a `failed` record; another person's
/// statement answers as one that is not there, and the access check records the refusal. With a token, only the scope
/// `write` cancels an open statement that may write (`403`, class [`TOKEN_SCOPE`]).
pub(in crate::statement_api) async fn cancel(
    State(api): State<StatementApi>,
    caught: Caught,
    recorder: Recorder,
    cap: Option<Extension<TokenCap>>,
    path: Result<Path<(String, String)>, PathRejection>,
) -> Result<ApiJson<StatementBody>, HttpError> {
    let (owner, id) = statement_path(caught, path)?;
    let of = match cap {
        Some(Extension(cap)) if cap.scope != CapScope::Write => Cancels::OnlyReads,
        _ => Cancels::Any,
    };
    // In the request's own task, so a dropped request cannot part the engine's cancel from its record.
    let work = async move { cancel_one(&api, &owner, id, &recorder, of).await };
    tokio::spawn(trace::carry(work))
        .await
        .map_err(|e| {
            internal(if e.is_panic() {
                "the cancel's task panicked"
            } else {
                "the cancel's task was stopped"
            })
        })?
        .map(ApiJson)
}

/// Which of the owner's open statements a cancel may end.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::statement_api) enum Cancels {
    /// Each.
    Any,
    /// Those of a session that only reads.
    OnlyReads,
}

impl Cancels {
    /// Refuses `row` when it is open and may write, and this cancel may not end such a one.
    fn check(self, row: &Statement) -> Result<(), HttpError> {
        if self == Self::Any || row.state.is_final() || row.mode == SessionMode::Read {
            return Ok(());
        }
        Err(HttpError(
            ApiError::new(
                ErrorCode::PermissionDenied,
                "This token's scope does not cover cancelling a statement that may write.",
            )
            .with_class(TOKEN_SCOPE, None)
            .with_hint("Use a token with the scope write, or the console."),
        ))
    }
}

/// Cancels one statement as [`cancel`] says (its audit record included) and answers it as it then is.
pub(in crate::statement_api) async fn cancel_one(
    api: &StatementApi,
    owner: &Owner,
    id: Uuid,
    recorder: &Recorder,
    of: Cancels,
) -> Result<StatementBody, HttpError> {
    let Some(row) = own_row(api, owner, id, &Origin::Console).await? else {
        let theirs = statements::belongs_to_another(&api.store, owner, id)
            .await
            .map_err(store_internal)?;
        return Err(HttpError(if theirs {
            ApiError::hidden()
        } else {
            ApiError::not_found()
        }));
    };
    if is_expired(api, &row) {
        return Err(record_failed_cancel(api, owner, recorder, &row, expired()).await);
    }
    let (row, live) = cancel_row(api, owner, row, Some(recorder), of).await?;
    let (compute, _) = place(api, owner, &row, None).await?;
    Ok(body(&row, &compute, live))
}

/// Cancels a live row and answers it as it then is. `recorder`: where a person's cancel leaves its audit record; the
/// platform's own cancel of an alert's statement has none.
pub(in crate::statement_api) async fn cancel_row(
    api: &StatementApi,
    owner: &Owner,
    row: Statement,
    recorder: Option<&Recorder>,
    of: Cancels,
) -> Result<(Statement, Live), HttpError> {
    let (id, origin) = (row.id, row.origin.clone());
    let (mut row, mut live) = follow(api, owner, row, Duration::ZERO).await?;
    of.check(&row)?;
    if (row.state, row.member_id) == (StatementState::Pending, None) {
        // Never submitted: cancelled at once, but only while it still names no member. A submit task that
        // recorded one meanwhile may be submitting, so that row goes to the engine's cancel below.
        let mut tx = begin(api, owner).await?;
        let unsubmitted = statements::end_pending_in(
            &mut tx,
            owner,
            id,
            &End::Cancelled,
            api.clock.now(),
            Unsubmitted::Only,
        )
        .await
        .map_err(store_internal)?;
        if let (true, Some(recorder)) = (unsubmitted, recorder) {
            record_cancel(recorder, &mut tx, &row).await?;
        }
        tx.commit().await.map_err(store_internal)?;
        if !unsubmitted {
            row = live_row(api, owner, id, &origin).await?;
            // A repeat with a wider token may have submitted it as one that writes.
            of.check(&row)?;
        }
    }
    if let (StatementState::Pending | StatementState::Running, Some(member_id)) =
        (row.state, row.member_id)
    {
        let (_, target) = place(api, owner, &row, Some(member_id)).await?;
        match target {
            // The member is gone: a pending row's submit may have reached it (the housekeeping ends it
            // `OUTCOME_UNKNOWN`); a running one was ended `MEMBER_LOST` by `follow`.
            None => {}
            Some(target) => {
                match stop_on_engine(&*api.engine, &target).await {
                    Stop::Cancelled => {
                        // Recorded also when the row ended meanwhile: the engine had this cancel.
                        let mut tx = begin(api, owner).await?;
                        let now = api.clock.now();
                        statements::finish_in(&mut tx, owner, id, &End::Cancelled, now)
                            .await
                            .map_err(store_internal)?;
                        if let Some(recorder) = recorder {
                            record_cancel(recorder, &mut tx, &row).await?;
                        }
                        tx.commit().await.map_err(store_internal)?;
                        release(api, &target).await;
                    }
                    Stop::Ended(Some(progress)) => {
                        let result = matches!(progress, Progress::Succeeded { .. });
                        settle(api, owner, id, progress, &mut live).await?;
                        if !result {
                            release(api, &target).await;
                        }
                    }
                    Stop::Ended(None) => {}
                    Stop::NoAnswer => {
                        let error = HttpError(ApiError::new(
                            ErrorCode::Unavailable,
                            "The compute did not answer the cancel; try again.",
                        ));
                        return Err(match recorder {
                            Some(recorder) => {
                                record_failed_cancel(api, owner, recorder, &row, error).await
                            }
                            None => error,
                        });
                    }
                }
            }
        }
    }
    let row = live_row(api, owner, id, &origin).await?;
    if row.state != StatementState::Failed {
        live.message = None;
    }
    Ok((row, live))
}

/// What became of a cancel sent to a member.
pub(in crate::statement_api) enum Stop {
    /// The engine stopped the statement, or no longer knows it.
    Cancelled,
    /// The statement had ended before the cancel reached it, with its end when the member told it in time.
    Ended(Option<Progress>),
    /// The member did not answer.
    NoAnswer,
}

/// Cancels the statement at `target`. No transaction may be open: the member has [`CANCEL_CALL`] to answer.
pub(in crate::statement_api) async fn stop_on_engine(
    engine: &dyn StatementEngine,
    target: &Target,
) -> Stop {
    match tokio::time::timeout(CANCEL_CALL, engine.cancel(target)).await {
        Ok(Ok(CancelAnswer::Cancelled | CancelAnswer::Unknown)) => Stop::Cancelled,
        Ok(Ok(CancelAnswer::AlreadyEnded)) => {
            let progress =
                tokio::time::timeout(PROGRESS_SLACK, engine.progress(target, Duration::ZERO)).await;
            Stop::Ended(progress.ok().and_then(Result::ok))
        }
        Ok(Err(_)) | Err(_) => Stop::NoAnswer,
    }
}
