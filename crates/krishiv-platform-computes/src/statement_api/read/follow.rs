// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI

//! Following a submitted statement to its end.

use super::*;
use crate::statement_history::keep_error;

/// The compute's name and the target of the row's member, when the member is not gone.
pub(in crate::statement_api) async fn place(
    api: &StatementApi,
    owner: &Owner,
    s: &Statement,
    member_id: Option<Uuid>,
) -> Result<(String, Option<Target>), HttpError> {
    let placement = statements::placement(&api.store, owner, s.compute_id, member_id)
        .await
        .map_err(store_internal)?
        .ok_or_else(|| internal("a statement's compute row is gone"))?;
    let target = member_id
        .zip(placement.member_address)
        .map(|(member_id, address)| Target {
            act_as: ActAs::on(placement.member_act_as_statement, s.id, s.created_at),
            member_id,
            address,
            principal: owner.principal,
            session_id: s.session_id,
            operation_id: s.operation_id,
            mode: s.mode,
            engine_handle: s.engine_handle.clone(),
        });
    Ok((placement.compute_name, target))
}

/// Ends the row as the engine's progress says; `Running` writes nothing. The engine's message and row count go
/// to `live` (never to the row).
pub(super) async fn settle(
    api: &StatementApi,
    owner: &Owner,
    id: Uuid,
    progress: Progress,
    live: &mut Live,
) -> Result<(), HttpError> {
    let end = match progress {
        Progress::Running => return Ok(()),
        Progress::Succeeded { row_count } => {
            live.row_count = row_count;
            End::Succeeded
        }
        Progress::Failed(failure) => {
            live.message = Some(failure.message.clone());
            keep_error(&api.store, owner, id, &failure).await;
            End::Failed {
                error: Some(failure.detail()),
                class: failure.class,
            }
        }
        Progress::Cancelled => End::EngineCancelled,
        Progress::Unknown => End::Failed {
            class: OUTCOME_UNKNOWN.to_owned(),
            error: Some(ErrorDetail::Platform(OUTCOME_UNKNOWN_MESSAGE)),
        },
    };
    statements::finish(&api.store, owner, id, &end, api.clock.now())
        .await
        .map_err(store_internal)?;
    Ok(())
}

/// Frees an ended statement's session on its member, after the row's final write.
pub(in crate::statement_api) async fn release(api: &StatementApi, target: &Target) {
    let _ = tokio::time::timeout(RELEASE_CALL, api.engine.release(target)).await;
}

/// Follows the row for up to `wait`: a `pending` row is read again every [`StatementApi::row_poll`]; a `running`
/// one asks its member and ends as the engine answers, or `KRISHIV_STATEMENT_MEMBER_LOST` when the member is gone.
/// A call with no answer leaves the row as it is.
pub(in crate::statement_api) async fn follow(
    api: &StatementApi,
    owner: &Owner,
    s: Statement,
    wait: Duration,
) -> Result<(Statement, Live), HttpError> {
    follow_keeping(api, owner, s, wait, Message::Answered).await
}

/// Whether the caller of [`follow_keeping`] answers a failure's message it meets (in [`Live`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Message {
    /// Answered: nothing is left to read of an end without a result, so its session is released.
    Answered,
    /// Not answered (a page read): a failure's session stays for the state route to read its message.
    Kept,
}

/// [`follow`], with the caller saying whether it answers a failure's message.
pub(super) async fn follow_keeping(
    api: &StatementApi,
    owner: &Owner,
    mut s: Statement,
    wait: Duration,
    message: Message,
) -> Result<(Statement, Live), HttpError> {
    let deadline = Instant::now() + wait;
    let mut live = Live::default();
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        match s.state {
            StatementState::Pending => {
                if left.is_zero() {
                    break;
                }
                tokio::time::sleep(api.row_poll.min(left)).await;
            }
            StatementState::Running => {
                let (_, target) = place(api, owner, &s, s.member_id).await?;
                let Some(target) = target else {
                    let end = End::Failed {
                        class: MEMBER_LOST.to_owned(),
                        error: Some(ErrorDetail::Platform(MEMBER_LOST_MESSAGE)),
                    };
                    statements::finish(&api.store, owner, s.id, &end, api.clock.now())
                        .await
                        .map_err(store_internal)?;
                    s = again(api, owner, &s).await?;
                    continue;
                };
                let asked =
                    tokio::time::timeout(left + PROGRESS_SLACK, api.engine.progress(&target, left))
                        .await;
                match asked {
                    Ok(Ok(Progress::Running)) => {
                        if Instant::now() >= deadline {
                            break;
                        }
                        // An early answer: ask again after a poll.
                        tokio::time::sleep(api.row_poll.min(left)).await;
                    }
                    Ok(Ok(progress)) => {
                        // The answer carries a failure's message, so nothing is left to read of an end
                        // without a result.
                        let result = matches!(progress, Progress::Succeeded { .. });
                        let unanswered =
                            message == Message::Kept && matches!(progress, Progress::Failed(_));
                        settle(api, owner, s.id, progress, &mut live).await?;
                        if !result && !unanswered {
                            release(api, &target).await;
                        }
                    }
                    Ok(Err(_)) | Err(_) => break,
                }
            }
            StatementState::Succeeded
            | StatementState::Failed
            | StatementState::Cancelled
            | StatementState::NotStarted => break,
        }
        s = again(api, owner, &s).await?;
    }
    // A message is the row's only while the row ended with the engine's failure that carried it.
    if s.state != StatementState::Failed {
        live.message = None;
    }
    Ok((s, live))
}

/// Whether an operation was sent before it is followed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::statement_api) enum Sent {
    /// The engine just said that it knows the operation.
    Known,
    /// Another submit task recorded the row and may be about to send it.
    Maybe,
}

/// What [`reattach`] learned of an operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::statement_api) enum Followed {
    /// The engine answered that it does not know the operation, and the row is as it was ([`Sent::Maybe`]).
    NotThere,
    /// Anything else: the engine has it, its member is gone, or the engine or the store gave no answer. The row may
    /// still be `pending`.
    Other,
}

/// Follows the operation on `member_id` instead of sending it: the engine knows it, or another submit recorded the
/// row first. A gone member ends the row `KRISHIV_STATEMENT_OUTCOME_UNKNOWN`; no answer leaves it `pending` for the
/// housekeeping, and so does an operation the engine does not know while it may still be on its way
/// ([`Sent::Maybe`]).
pub(in crate::statement_api) async fn reattach(
    api: &StatementApi,
    owner: &Owner,
    s: &Statement,
    member_id: Uuid,
    sent: Sent,
) -> Followed {
    let Ok((_, target)) = place(api, owner, s, Some(member_id)).await else {
        return Followed::Other;
    };
    let Some(target) = target else {
        let end = End::Failed {
            class: OUTCOME_UNKNOWN.to_owned(),
            error: Some(ErrorDetail::Platform(OUTCOME_UNKNOWN_MESSAGE)),
        };
        let _ = statements::finish(&api.store, owner, s.id, &end, api.clock.now()).await;
        return Followed::Other;
    };
    let Ok(Ok(progress)) =
        tokio::time::timeout(PROGRESS_SLACK, api.engine.progress(&target, Duration::ZERO)).await
    else {
        return Followed::Other;
    };
    if progress == Progress::Unknown && sent == Sent::Maybe {
        return Followed::NotThere;
    }
    if progress != Progress::Unknown {
        // The engine has it: `running` first, so the row records its member and start.
        let _ = statements::submitted(
            &api.store,
            owner,
            s.id,
            member_id,
            target.engine_handle.as_deref(),
            api.clock.now(),
        )
        .await;
    }
    // A failure's message is answered to nobody here, so its session stays for the state route to read it.
    let nothing_to_read = matches!(progress, Progress::Cancelled | Progress::Unknown);
    let settled = settle(api, owner, s.id, progress, &mut Live::default()).await;
    if nothing_to_read && settled.is_ok() {
        release(api, &target).await;
    }
    Followed::Other
}

/// The engine's message of a `failed` row it refused at the submit, while this process remembers it.
pub(in crate::statement_api) fn refusal_text(api: &StatementApi, s: &Statement) -> Option<String> {
    if s.state != StatementState::Failed {
        return None;
    }
    api.refusals.message(s.id, s.error_class.as_deref()?)
}

/// The engine's message of a `failed` row's engine error, while its member holds the result.
pub(super) async fn engine_message(
    api: &StatementApi,
    owner: &Owner,
    s: &Statement,
) -> Option<String> {
    let engine_error = s.error.as_ref().is_some_and(|e| e.get("message").is_none());
    if s.state != StatementState::Failed || !engine_error {
        return None;
    }
    let (_, target) = place(api, owner, s, s.member_id).await.ok()?;
    let target = target?;
    let progress =
        tokio::time::timeout(PROGRESS_SLACK, api.engine.progress(&target, Duration::ZERO))
            .await
            .ok()?
            .ok()?;
    match progress {
        Progress::Failed(f) if Some(&f.class) == s.error_class.as_ref() => {
            // Answered: nothing is left to read of it.
            release(api, &target).await;
            Some(f.message)
        }
        _ => None,
    }
}
