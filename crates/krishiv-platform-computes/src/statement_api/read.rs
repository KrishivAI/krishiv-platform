// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The statement's own person's routes: its state, one page of its result, its cancel; and following an
//! operation on its member, which the run route's wait shares.
//!
//! **The lookup:** only the caller's own console rows; a removed row, another person's or an MCP row is `404`. A
//! row with `finished_at` set and `expires_at <= now` is gone, `410 KRISHIV_STATEMENT_EXPIRED`, before the
//! housekeeping removes it; a `pending` or `running` row is never expired.

use std::time::Duration;

use axum::Extension;
use axum::extract::rejection::PathRejection;
use axum::extract::{Path, State};
use jiff::Timestamp;
use krishiv_platform_api::audited::{Attempt, Changed, Recorder};
use krishiv_platform_api::{ApiJson, ApiQuery, CapScope, HttpError, TOKEN_SCOPE, TokenCap};
use krishiv_platform_engine_client::SessionMode;
use krishiv_platform_engine_client::load::LoadStep;
use krishiv_platform_store::TenantTx;
use krishiv_platform_store::records::audit::{Object, RecordTable};
use krishiv_platform_types::log::Cause;
use krishiv_platform_types::{
    ApiError, ComputeId, ErrorCode, OperationId, PlatformId, StatementId, WorkspaceId,
};
use tokio::time::Instant;
use uuid::Uuid;

use super::engine::{
    ActAs, CANCEL_CALL, CONSOLE_PAGE, CancelAnswer, NoAnswer, PAGE_CALL, PageRead, Progress,
    RELEASE_CALL, Target,
};
use super::rows::ResultTypes;
use super::{
    Caught, Live, MAX_PAGE_TOKEN, ResultColumn, ResultLimits, ResultPage, ResultQuery, StateQuery,
    StatementApi, StatementBody, body, caller, internal, invalid, statement_path, store_internal,
    wait,
};
use crate::statements::{
    self, EXPIRED, End, ErrorDetail, MEMBER_LOST, MEMBER_LOST_MESSAGE, OUTCOME_UNKNOWN,
    OUTCOME_UNKNOWN_MESSAGE, Origin, Owner, ROW_TOO_LARGE, Statement, StatementState, Unsubmitted,
};

/// A progress call's bound beyond its own wait.
pub(super) const PROGRESS_SLACK: Duration = Duration::from_secs(2);

/// The class the result route answers for a statement still `pending`.
pub const NOT_FINISHED: &str = "KRISHIV_STATEMENT_NOT_FINISHED";

/// The class the result route answers for a `cancelled` statement.
pub const CANCELLED: &str = "KRISHIV_STATEMENT_CANCELLED";

/// The class the result route answers for a page the compute no longer holds while the result lives: pages are
/// read forward, and only the last one can be read again.
pub const PAGE_GONE: &str = "KRISHIV_STATEMENT_PAGE_GONE";

/// The class the result route answers for a page whose rows hold a type, or a value of one, the console does not
/// show (a union, an encoded column, a date outside the years -9999 to 9999): the message names the type.
pub const TYPE_NOT_SHOWN: &str = "KRISHIV_STATEMENT_TYPE_NOT_SHOWN";

fn expired() -> HttpError {
    HttpError(
        ApiError::gone("This query's result is no longer kept. Run it again.")
            .with_class(EXPIRED, None),
    )
}

/// The caller's own console row `id`, as the routes may read it.
pub(super) async fn console_row(
    api: &StatementApi,
    owner: &Owner,
    id: Uuid,
) -> Result<Statement, HttpError> {
    let row = own_row(api, owner, id)
        .await?
        .ok_or_else(|| HttpError(ApiError::not_found()))?;
    if is_expired(api, &row) {
        return Err(expired());
    }
    Ok(row)
}

/// The caller's own console row `id`, also an expired one.
async fn own_row(
    api: &StatementApi,
    owner: &Owner,
    id: Uuid,
) -> Result<Option<Statement>, HttpError> {
    Ok(statements::get(&api.store, owner, id)
        .await
        .map_err(store_internal)?
        .filter(|s| s.origin == Origin::Console))
}

/// The row of the caller's own table load `id` whose rows a person may read: a preview's.
async fn preview_row(api: &StatementApi, owner: &Owner, id: Uuid) -> Result<Statement, HttpError> {
    let row = statements::get(&api.store, owner, id)
        .await
        .map_err(store_internal)?
        .filter(|s| s.origin == Origin::Load && s.mode == SessionMode::Load(LoadStep::Preview))
        .ok_or_else(|| HttpError(ApiError::not_found()))?;
    if is_expired(api, &row) {
        return Err(expired());
    }
    Ok(row)
}

/// The row `s` as it is now, looked up as the route that read it did.
async fn again(api: &StatementApi, owner: &Owner, s: &Statement) -> Result<Statement, HttpError> {
    match s.origin {
        Origin::Load => preview_row(api, owner, s.id).await,
        Origin::Console | Origin::Mcp { .. } | Origin::Lineage => {
            console_row(api, owner, s.id).await
        }
    }
}

fn is_expired(api: &StatementApi, row: &Statement) -> bool {
    row.finished_at.is_some() && row.expires_at <= api.clock.now()
}

/// The compute's name and the target of the row's member, when the member is not gone.
async fn place(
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
async fn settle(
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
            End::Failed {
                error: Some(failure.detail()),
                class: failure.class,
            }
        }
        Progress::Cancelled => End::Cancelled,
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
pub(super) async fn release(api: &StatementApi, target: &Target) {
    let _ = tokio::time::timeout(RELEASE_CALL, api.engine.release(target)).await;
}

/// Follows the row for up to `wait`: a `pending` row is read again every [`StatementApi::row_poll`]; a `running`
/// one asks its member and ends as the engine answers, or `KRISHIV_STATEMENT_MEMBER_LOST` when the member is gone.
/// A call with no answer leaves the row as it is.
pub(super) async fn follow(
    api: &StatementApi,
    owner: &Owner,
    s: Statement,
    wait: Duration,
) -> Result<(Statement, Live), HttpError> {
    follow_keeping(api, owner, s, wait, Message::Answered).await
}

/// Whether the caller of [`follow_keeping`] answers a failure's message it meets (in [`Live`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Message {
    /// Answered: nothing is left to read of an end without a result, so its session is released.
    Answered,
    /// Not answered (a page read): a failure's session stays for the state route to read its message.
    Kept,
}

/// [`follow`], with the caller saying whether it answers a failure's message.
async fn follow_keeping(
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
pub(super) enum Sent {
    /// The engine just said that it knows the operation.
    Known,
    /// Another submit task recorded the row and may be about to send it.
    Maybe,
}

/// Follows the operation on `member_id` instead of sending it: the engine knows it, or another submit recorded the
/// row first. A gone member ends the row `KRISHIV_STATEMENT_OUTCOME_UNKNOWN`; no answer leaves it `pending` for the
/// housekeeping, and so does an operation the engine does not know while it may still be on its way
/// ([`Sent::Maybe`]).
pub(super) async fn reattach(
    api: &StatementApi,
    owner: &Owner,
    s: &Statement,
    member_id: Uuid,
    sent: Sent,
) {
    let Ok((_, target)) = place(api, owner, s, Some(member_id)).await else {
        return;
    };
    let Some(target) = target else {
        let end = End::Failed {
            class: OUTCOME_UNKNOWN.to_owned(),
            error: Some(ErrorDetail::Platform(OUTCOME_UNKNOWN_MESSAGE)),
        };
        let _ = statements::finish(&api.store, owner, s.id, &end, api.clock.now()).await;
        return;
    };
    let Ok(Ok(progress)) =
        tokio::time::timeout(PROGRESS_SLACK, api.engine.progress(&target, Duration::ZERO)).await
    else {
        return;
    };
    if progress == Progress::Unknown && sent == Sent::Maybe {
        return;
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
}

/// The engine's message of a `failed` row it refused at the submit, while this process remembers it.
pub(super) fn refusal_text(api: &StatementApi, s: &Statement) -> Option<String> {
    if s.state != StatementState::Failed {
        return None;
    }
    api.refusals.message(s.id, s.error_class.as_deref()?)
}

/// The engine's message of a `failed` row's engine error, while its member holds the result.
async fn engine_message(api: &StatementApi, owner: &Owner, s: &Statement) -> Option<String> {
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

/// `GET /api/v1/w/{ws}/statements/{statement}`.
pub(super) async fn state(
    State(api): State<StatementApi>,
    caught: Caught,
    path: Result<Path<(String, String)>, PathRejection>,
    ApiQuery(query): ApiQuery<StateQuery>,
) -> Result<ApiJson<StatementBody>, HttpError> {
    let (owner, id) = statement_path(caught, path)?;
    let wait = wait(query.wait_timeout, 0)?;
    let row = console_row(&api, &owner, id).await?;
    let (row, mut live) = follow(&api, &owner, row, wait).await?;
    if live.message.is_none() {
        live.message = refusal_text(&api, &row);
    }
    if live.message.is_none() {
        live.message = engine_message(&api, &owner, &row).await;
    }
    let (compute, _) = place(&api, &owner, &row, None).await?;
    Ok(ApiJson(body(&row, &compute, live)))
}

/// The answer to a page read of a statement neither `running` nor `succeeded`.
pub(super) fn not_succeeded(s: &Statement) -> HttpError {
    let error = match s.state {
        StatementState::Pending | StatementState::Running => ApiError::new(
            ErrorCode::NotReady,
            "This query has not finished. Its result is not ready yet.",
        )
        .with_class(NOT_FINISHED, None),
        StatementState::Cancelled => ApiError::new(
            ErrorCode::Conflict,
            "This query was cancelled, so it has no result.",
        )
        .with_class(CANCELLED, None),
        StatementState::Failed | StatementState::NotStarted | StatementState::Succeeded => {
            let class = s.error_class.clone().unwrap_or_default();
            let sqlstate = s
                .error
                .as_ref()
                .and_then(|e| e.get("sqlstate"))
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned);
            ApiError::new(
                ErrorCode::Conflict,
                "This query did not finish, so it has no result.",
            )
            .with_class(class, sqlstate)
        }
    };
    HttpError(error)
}

/// The cause of a result read's `503`, as an event of the program's log (its writer never blocks a worker): the
/// statement, the member and what the call met. A [`Cause`] holds no value of the result and no text of the
/// engine's (rule 5).
fn log_unavailable(statement: Uuid, target: &Target, cause: &Cause) {
    let cause = Cause::new("statement ")
        .plain(&statement.to_string())
        .words(" member ")
        .plain(&target.member_id.to_string())
        .words(": ")
        .cause(cause);
    tracing::warn!(cause = %cause, "a statement's result page is unavailable");
}

/// `GET /api/v1/w/{ws}/statements/{statement}/result`.
pub(super) async fn result(
    State(api): State<StatementApi>,
    caught: Caught,
    path: Result<Path<(String, String)>, PathRejection>,
    ApiQuery(query): ApiQuery<ResultQuery>,
) -> Result<ApiJson<ResultPage>, HttpError> {
    let (owner, id) = statement_path(caught, path)?;
    // The client's token is the member's cursor as the last page answered it; the member checks it. Pages are read
    // forward: the last one may be read again, an earlier one the member dropped is `PAGE_GONE`. The row keeps the
    // newest cursor (`page_read`) as the resume point of a whole-result read (the download, a later slice), not as
    // a check of this token.
    let token = page_token(query.page_token)?;
    Ok(ApiJson(page_of(&api, &owner, id, token).await?))
}

/// `GET /api/v1/w/{ws}/table-loads/{operation}/preview`.
pub(super) async fn load_preview(
    State(api): State<StatementApi>,
    caught: Caught,
    path: Result<Path<(String, String)>, PathRejection>,
    ApiQuery(query): ApiQuery<ResultQuery>,
) -> Result<ApiJson<ResultPage>, HttpError> {
    let caller = caller(caught)?;
    let missing = || HttpError(ApiError::not_found());
    let Path((ws, operation)) = path.map_err(|_| missing())?;
    let workspace: WorkspaceId = ws.parse().map_err(|_| missing())?;
    let operation: OperationId = operation.parse().map_err(|_| missing())?;
    let owner = Owner {
        org_id: caller.org_id,
        workspace_id: workspace.as_uuid(),
        principal: caller.principal_id,
    };
    let page = load_page(&api, &owner, operation.as_uuid(), query.page_token).await?;
    Ok(ApiJson(page))
}

/// The token as a caller sent it: an empty one is none, a longer one than any given is refused.
fn page_token(token: Option<String>) -> Result<Option<String>, HttpError> {
    let token = token.filter(|t| !t.is_empty());
    if token.as_ref().is_some_and(|t| t.len() > MAX_PAGE_TOKEN) {
        return Err(invalid("The page token is not one this route gave."));
    }
    Ok(token)
}

/// One page of a statement's result, at `token` (none: the first).
pub(super) async fn page_of(
    api: &StatementApi,
    owner: &Owner,
    id: Uuid,
    token: Option<String>,
) -> Result<ResultPage, HttpError> {
    let row = console_row(api, owner, id).await?;
    page_of_row(api, owner, row, token).await
}

/// One page of the rows of the caller's own table-load preview `id`, at `token` (none: the first).
///
/// # Errors
/// As the statements' result route: `404` for any other row, a load that writes included.
pub async fn load_page(
    api: &StatementApi,
    owner: &Owner,
    id: Uuid,
    token: Option<String>,
) -> Result<ResultPage, HttpError> {
    let token = page_token(token)?;
    let row = preview_row(api, owner, id).await?;
    page_of_row(api, owner, row, token).await
}

/// When the caller's own console statement `id` finished, if it may be shared: it succeeded and its
/// result is still kept.
///
/// # Errors
/// `404` for any other row, `410` for an expired one, and the result route's answer for one that
/// did not succeed.
pub async fn share_source(
    api: &StatementApi,
    owner: &Owner,
    id: Uuid,
) -> Result<Option<Timestamp>, HttpError> {
    Ok(shareable(api, owner, id).await?.finished_at)
}

/// One page of the rows of the caller's own succeeded console statement `id`, at `token` (none:
/// the first), for the copy a result share keeps.
///
/// # Errors
/// As [`share_source`], and as the statements' result route for the page.
pub async fn share_page(
    api: &StatementApi,
    owner: &Owner,
    id: Uuid,
    token: Option<String>,
) -> Result<ResultPage, HttpError> {
    let token = page_token(token)?;
    let row = shareable(api, owner, id).await?;
    page_of_row(api, owner, row, token).await
}

async fn shareable(api: &StatementApi, owner: &Owner, id: Uuid) -> Result<Statement, HttpError> {
    let row = console_row(api, owner, id).await?;
    if row.state == StatementState::Succeeded {
        Ok(row)
    } else {
        Err(not_succeeded(&row))
    }
}

async fn page_of_row(
    api: &StatementApi,
    owner: &Owner,
    row: Statement,
    token: Option<String>,
) -> Result<ResultPage, HttpError> {
    let id = row.id;
    // A running statement's pages are read as its rows come: a page waits a while for more, then answers what it has
    // (maybe none) with the next page at the same place; the last has no next page once the statement ends.
    if !matches!(
        row.state,
        StatementState::Running | StatementState::Succeeded
    ) {
        return Err(not_succeeded(&row));
    }
    let (_, target) = place(api, owner, &row, row.member_id).await?;
    let target = target.ok_or_else(expired)?;
    // Before the engine is asked: a result being read is the most recent, so a new statement releases others first.
    statements::reading(&api.store, owner, id, api.clock.now())
        .await
        .map_err(store_internal)?;
    // The result's types: the first page reads them from the result's schema, later pages from the row.
    let known = token
        .as_ref()
        .and(row.result_types.as_ref())
        .and_then(ResultTypes::from_value);
    let read = tokio::time::timeout(
        PAGE_CALL,
        api.engine
            .page(&target, token.as_deref(), known.as_ref(), CONSOLE_PAGE),
    )
    .await;
    let unavailable = || {
        HttpError(ApiError::new(
            ErrorCode::Unavailable,
            "The compute did not answer. Try again.",
        ))
    };
    let page = match read {
        Ok(Ok(PageRead::Page(page))) => page,
        Ok(Ok(PageRead::RowTooLarge { bytes })) => {
            statements::row_too_large(&api.store, owner, id, api.clock.now())
                .await
                .map_err(store_internal)?;
            return Err(HttpError(
                ApiError::unprocessable(format!(
                    "A row of the result is {bytes} bytes, over the console's {} bytes: read it through a \
                     notebook or a client of the compute.",
                    CONSOLE_PAGE.row_bytes
                ))
                .with_class(ROW_TOO_LARGE, None),
            ));
        }
        Ok(Ok(PageRead::Gone)) => return Err(expired()),
        Ok(Ok(PageRead::PositionGone)) => {
            return Err(HttpError(
                ApiError::new(
                    ErrorCode::Conflict,
                    "The compute no longer holds this page: read forward, asking for the next page, or run the \
                     statement again.",
                )
                .with_class(PAGE_GONE, None),
            ));
        }
        Ok(Ok(PageRead::Ended(class))) => {
            // The operation failed or was cancelled while its pages were read: the row takes the engine's end, and
            // the read answers what a statement that is not `succeeded` answers. A failure's message is not this
            // answer's, so its session stays for the state route to answer it.
            let (ended, _) = follow_keeping(api, owner, row, Duration::ZERO, Message::Kept).await?;
            if matches!(
                ended.state,
                StatementState::Running | StatementState::Succeeded
            ) {
                log_unavailable(
                    id,
                    &target,
                    &Cause::new("the result's stream ended with the engine error ")
                        .plain(&class)
                        .words(" and the operation has not ended"),
                );
                return Err(unavailable());
            }
            return Err(not_succeeded(&ended));
        }
        Ok(Ok(PageRead::NotShown(what))) => {
            return Err(HttpError(
                ApiError::unprocessable(format!(
                    "The console cannot show this result: {what}. Read it through a notebook or a client of the \
                     compute."
                ))
                .with_class(TYPE_NOT_SHOWN, None),
            ));
        }
        Ok(Err(NoAnswer(cause))) => {
            log_unavailable(id, &target, &cause);
            return Err(unavailable());
        }
        Err(_) => {
            log_unavailable(id, &target, &"the page read ran past its bound".into());
            return Err(unavailable());
        }
    };
    statements::page_read(
        &api.store,
        owner,
        id,
        page.next_cursor.as_deref(),
        page.types.as_ref().and_then(ResultTypes::to_value).as_ref(),
        api.clock.now(),
    )
    .await
    .map_err(store_internal)?;
    Ok(ResultPage {
        columns: page
            .columns
            .into_iter()
            .map(|c| ResultColumn {
                name: c.name,
                type_name: c.type_name,
                nullable: c.nullable,
            })
            .collect(),
        rows: page.rows,
        next_page_token: page.next_cursor,
        oversized_row: page.oversized_row,
        limits: ResultLimits {
            rows: CONSOLE_PAGE.rows,
            bytes: CONSOLE_PAGE.bytes,
        },
    })
}

async fn begin(api: &StatementApi, owner: &Owner) -> Result<TenantTx, HttpError> {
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
pub(super) async fn cancel(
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
    tokio::spawn(async move { cancel_one(&api, &owner, id, &recorder, of).await })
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
pub(super) enum Cancels {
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
pub(super) async fn cancel_one(
    api: &StatementApi,
    owner: &Owner,
    id: Uuid,
    recorder: &Recorder,
    of: Cancels,
) -> Result<StatementBody, HttpError> {
    let Some(row) = own_row(api, owner, id).await? else {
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
        if unsubmitted {
            record_cancel(recorder, &mut tx, &row).await?;
        }
        tx.commit().await.map_err(store_internal)?;
        if !unsubmitted {
            row = console_row(api, owner, id).await?;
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
                let answer = tokio::time::timeout(CANCEL_CALL, api.engine.cancel(&target)).await;
                match answer {
                    Ok(Ok(CancelAnswer::Cancelled | CancelAnswer::Unknown)) => {
                        // Recorded also when the row ended meanwhile: the engine had this cancel.
                        let mut tx = begin(api, owner).await?;
                        let now = api.clock.now();
                        statements::finish_in(&mut tx, owner, id, &End::Cancelled, now)
                            .await
                            .map_err(store_internal)?;
                        record_cancel(recorder, &mut tx, &row).await?;
                        tx.commit().await.map_err(store_internal)?;
                        release(api, &target).await;
                    }
                    Ok(Ok(CancelAnswer::AlreadyEnded)) => {
                        if let Ok(Ok(progress)) = tokio::time::timeout(
                            PROGRESS_SLACK,
                            api.engine.progress(&target, Duration::ZERO),
                        )
                        .await
                        {
                            let result = matches!(progress, Progress::Succeeded { .. });
                            settle(api, owner, id, progress, &mut live).await?;
                            if !result {
                                release(api, &target).await;
                            }
                        }
                    }
                    Ok(Err(_)) | Err(_) => {
                        let error = HttpError(ApiError::new(
                            ErrorCode::Unavailable,
                            "The compute did not answer the cancel; try again.",
                        ));
                        return Err(record_failed_cancel(api, owner, recorder, &row, error).await);
                    }
                }
            }
        }
    }
    let row = console_row(api, owner, id).await?;
    if row.state != StatementState::Failed {
        live.message = None;
    }
    let (compute, _) = place(api, owner, &row, None).await?;
    Ok(body(&row, &compute, live))
}

#[cfg(test)]
mod tests {
    use std::io;
    use std::sync::{Arc, Mutex, PoisonError};

    use tracing_subscriber::layer::SubscriberExt as _;
    use uuid::Uuid;

    use super::{Cause, Target, log_unavailable};

    #[derive(Clone, Default)]
    struct Buffer(Arc<Mutex<Vec<u8>>>);

    impl io::Write for Buffer {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn an_unavailable_pages_line_names_the_statement_the_member_and_the_whole_cause() {
        let cause =
            Cause::new("gRPC status Internal, its message ").length_of("a 'hunter2' value!!");
        let target = Target {
            member_id: Uuid::from_u128(7),
            address: "127.0.0.1:1".to_owned(),
            principal: Uuid::nil(),
            session_id: Uuid::nil(),
            operation_id: Uuid::nil(),
            mode: krishiv_platform_engine_client::SessionMode::Read,
            engine_handle: None,
            act_as: None,
        };
        let out = Buffer::default();
        let subscriber = tracing_subscriber::registry()
            .with(krishiv_platform_telemetry::JsonLines::new(out.clone()));
        tracing::subscriber::with_default(subscriber, || {
            log_unavailable(Uuid::from_u128(5), &target, &cause);
        });
        let bytes = out.0.lock().unwrap_or_else(PoisonError::into_inner);
        let line = String::from_utf8_lossy(&bytes);
        for part in [
            r#""level":"warn""#,
            "statement 00000000-0000-0000-0000-000000000005",
            "member 00000000-0000-0000-0000-000000000007",
            "gRPC status Internal, its message <text, 19 bytes>",
        ] {
            assert!(line.contains(part), "{part} in {line}");
        }
    }
}
