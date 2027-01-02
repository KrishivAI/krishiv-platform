// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The statement's own person's routes: its state, one page of its result, its cancel; and following an
//! operation on its member, which the run route's wait shares.
//!
//! **The lookup:** the routes read only the caller's own console rows; a removed row, another person's, an MCP or an
//! alert's row is `404` (the alerts' own calls, in `alerts`, read only an alert's rows). A
//! row with `finished_at` set and `expires_at <= now` is gone, `410 KRISHIV_STATEMENT_EXPIRED`, before the
//! housekeeping removes it; a `pending` or `running` row is never expired.

use std::time::Duration;

use axum::Extension;
use axum::extract::rejection::PathRejection;
use axum::extract::{Path, State};
use axum::response::{IntoResponse, Response};
use krishiv_platform_api::audited::{Attempt, Changed, Recorder};
use krishiv_platform_api::{ApiJson, ApiQuery, CapScope, HttpError, TOKEN_SCOPE, TokenCap, trace};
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
    ActAs, CANCEL_CALL, CONSOLE_PAGE, CancelAnswer, NoAnswer, PAGE_CALL, Page, PageRead, Progress,
    RELEASE_CALL, Target,
};
use super::rows::ResultTypes;
use super::{
    CANCEL, Caught, Live, MAX_PAGE_TOKEN, ResultColumn, ResultLimits, ResultPage, ResultQuery,
    StateQuery, StatementApi, StatementBody, body, caller, internal, invalid, statement_path,
    store_internal, wait,
};
use crate::statements::{
    self, EXPIRED, End, ErrorDetail, MEMBER_LOST, MEMBER_LOST_MESSAGE, OUTCOME_UNKNOWN,
    OUTCOME_UNKNOWN_MESSAGE, Origin, Owner, ROW_TOO_LARGE, Statement, StatementState, Unsubmitted,
};

mod cancel;
mod follow;
mod result;

pub(super) use cancel::begin;
pub(super) use cancel::cancel;
pub(super) use cancel::{Cancels, Stop, cancel_one, cancel_row, stop_on_engine};
use follow::{Message, engine_message, follow_keeping, settle};
pub(super) use follow::{Followed, Sent, follow, place, reattach, refusal_text, release};
pub use result::{load_page, share_page, share_source};
pub(super) use result::{load_preview, page_of, read_page, result};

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

pub(super) fn expired() -> HttpError {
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
    live_row(api, owner, id, &Origin::Console).await
}

/// The owner's row `id` of `origin`, not yet expired.
pub(super) async fn live_row(
    api: &StatementApi,
    owner: &Owner,
    id: Uuid,
    origin: &Origin,
) -> Result<Statement, HttpError> {
    let row = own_row(api, owner, id, origin)
        .await?
        .ok_or_else(|| HttpError(ApiError::not_found()))?;
    if is_expired(api, &row) {
        return Err(expired());
    }
    Ok(row)
}

/// The owner's row `id` of `origin`, also an expired one.
pub(super) async fn own_row(
    api: &StatementApi,
    owner: &Owner,
    id: Uuid,
    origin: &Origin,
) -> Result<Option<Statement>, HttpError> {
    Ok(statements::get(&api.store, owner, id)
        .await
        .map_err(store_internal)?
        .filter(|s| s.origin == *origin))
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
        Origin::Alert => live_row(api, owner, s.id, &s.origin).await,
        Origin::Console | Origin::Mcp { .. } | Origin::Lineage | Origin::Check => {
            console_row(api, owner, s.id).await
        }
    }
}

pub(super) fn is_expired(api: &StatementApi, row: &Statement) -> bool {
    row.finished_at.is_some() && row.expires_at <= api.clock.now()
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
