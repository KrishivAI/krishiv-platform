// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The routes of shared results: `/api/v1/w/{ws}/result-shares` and what is under it.

use axum::Json;
use axum::extract::{Path, RawQuery};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use krishiv_platform_api::audited::{Attempt, Changed, Recorder};
use krishiv_platform_api::idempotency::{self, IdempotentRequest, Reservation, StoredAnswer};
use krishiv_platform_api::openapi::{Answer, Doc, request_schema, schema};
use krishiv_platform_api::operation_routes::workspace_of;
use krishiv_platform_api::{
    ApiJson, ApiQuery, ApiRouter, Audit, Caller, Credential, HttpError, Method, MountError,
    QueryParam, RouteEntry, new_support_id, page, store_error,
};
use krishiv_platform_store::TenantTx;
use krishiv_platform_store::records::audit::{Object, RecordTable};
use krishiv_platform_types::log::Cause;
use krishiv_platform_types::{
    ApiError, ErrorCode, PageSize, PageToken, PlatformId, ResultShareId, StatementId, WorkspaceId,
};
use serde::Deserialize;
use uuid::Uuid;

use super::ResultShares;
use super::copy::Copy;
use super::create::{Made, Wanted, insert, shown};
use super::files::ShareFolder;
use super::read::Direction;
use super::source::Sharer;
use super::wire::{ChangeResultShare, CreateResultShare, ResultShare, ResultSharePage, SharedRows};
use crate::iceberg::cap::Cap;
use crate::iceberg::gate::Verb;
use crate::iceberg::routes::{Caught, caller as caught_caller};
use crate::table_loads::table::{api_error, internal};

const READ: Credential = Credential::Needs {
    verb: "read",
    resource_kind: "workspace",
};

/// `POST /api/v1/w/{ws}/result-shares`.
pub static CREATE: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/w/{ws}/result-shares",
    READ,
    Audit::Action("result_share.create"),
)
.phase(1)
.preview()
.cost(1, 12)
.doc(Doc {
    operation_id: "create_result_share",
    summary: "Shares a statement's result with people of the workspace, as the caller sees its rows.",
    request: Some(request_schema::<CreateResultShare>),
    answers: &[
        Answer::json(
            202,
            "The share, `copying`: its rows are copied in the background. Read it again until its `state` is \
             `ready` or `failed`.",
            schema::<ResultShare>,
        ),
        Answer::empty(409, "The statement has not succeeded, or sharing is switched off."),
        Answer::empty(410, "The result has expired."),
        Answer::empty(503, "Too many results are being copied. Try again shortly."),
    ],
});

/// `GET /api/v1/w/{ws}/result-shares?direction=with_me|by_me|all`.
pub static LIST: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/result-shares",
    READ,
    Audit::ReadNotRecorded,
)
.phase(1)
.preview()
.lists(&["created_at, newest first", "id"])
.query(&[QueryParam::required_one_of(
    "direction",
    "`with_me`: results shared with the caller; `by_me`: results the caller shared; `all`: every share of the \
     workspace, for its admins, without rows.",
    &["with_me", "by_me", "all"],
)])
.doc(Doc {
    operation_id: "list_result_shares",
    summary: "Results shared with the caller, or by it",
    request: None,
    answers: &[Answer::json(
        200,
        "One page of shares.",
        schema::<ResultSharePage>,
    )],
});

/// `GET /api/v1/w/{ws}/result-shares/{share}`.
pub static GET_ONE: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/result-shares/{share}",
    READ,
    Audit::ReadNotRecorded,
)
.phase(1)
.preview()
.doc(Doc {
    operation_id: "get_result_share",
    summary: "One share, without its rows",
    request: None,
    answers: &[Answer::json(200, "The share.", schema::<ResultShare>)],
});

/// `GET /api/v1/w/{ws}/result-shares/{share}/rows?page=`.
pub static READ_ROWS: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/result-shares/{share}/rows",
    READ,
    Audit::AuditedRead("result_share.read"),
)
.phase(1)
.preview()
.query(&[QueryParam::integer(
    "page",
    "The page of rows, from 1.",
    1,
    i32::MAX as u32,
    1,
)])
.doc(Doc {
    operation_id: "read_result_share",
    summary: "One page of a share's rows",
    request: None,
    answers: &[
        Answer::json(
            200,
            "One page of rows. Each read is recorded.",
            schema::<SharedRows>,
        ),
        Answer::empty(410, "`KRISHIV_RESULT_SHARE_ENDED`: the share has ended."),
    ],
});

/// `PATCH /api/v1/w/{ws}/result-shares/{share}`.
pub static CHANGE: RouteEntry = RouteEntry::new(
    Method::Patch,
    "/api/v1/w/{ws}/result-shares/{share}",
    READ,
    Audit::Action("result_share.update"),
)
.phase(1)
.preview()
.doc(Doc {
    operation_id: "change_result_share",
    summary: "Change who can read a share, or when it ends",
    request: Some(request_schema::<ChangeResultShare>),
    answers: &[
        Answer::json(200, "The share as it is now.", schema::<ResultShare>),
        Answer::empty(410, "`KRISHIV_RESULT_SHARE_ENDED`: the share has ended."),
    ],
});

/// `DELETE /api/v1/w/{ws}/result-shares/{share}`.
pub static END: RouteEntry = RouteEntry::new(
    Method::Delete,
    "/api/v1/w/{ws}/result-shares/{share}",
    READ,
    Audit::Action("result_share.end"),
)
.phase(1)
.preview()
.doc(Doc {
    operation_id: "end_result_share",
    summary: "End a share now",
    request: None,
    answers: &[
        Answer::empty(204, "Ended: nobody can read its rows any more."),
        Answer::empty(410, "`KRISHIV_RESULT_SHARE_ENDED`: the share has ended."),
    ],
});

/// The routes of shared results.
#[must_use]
pub fn entries() -> Vec<&'static RouteEntry> {
    vec![&CREATE, &LIST, &GET_ONE, &READ_ROWS, &CHANGE, &END]
}

/// The query of [`LIST`].
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ListQuery {
    direction: Direction,
    page_size: Option<u32>,
    page_token: Option<PageToken>,
}

/// The query of [`READ_ROWS`].
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RowsQuery {
    page: Option<u32>,
}

/// The caller, and the workspace and share of the path. An id that is none names no share.
fn on_share(
    caught: Caught,
    (ws, share): (&str, &str),
) -> Result<((Caller, Cap), Uuid, Uuid), HttpError> {
    let who = caught_caller(caught).map_err(|e| HttpError(api_error(e)))?;
    let workspace_id = workspace_of(ws).map_err(HttpError)?;
    let share: ResultShareId = share
        .parse()
        .map_err(|_| HttpError(ApiError::not_found()))?;
    Ok((who, workspace_id, share.as_uuid()))
}

/// Refuses a token that cannot write.
fn may_write(cap: &Cap) -> Result<(), HttpError> {
    if cap.covers(Verb::Write) {
        return Ok(());
    }
    Err(HttpError(ApiError::permission_denied(
        "This token cannot write.",
        serde_json::json!([]),
    )))
}

/// Mounts the routes.
///
/// # Errors
///
/// When the router refuses a route.
pub fn mount_result_shares<S>(
    router: ApiRouter<S>,
    shares: &ResultShares,
) -> Result<ApiRouter<S>, MountError>
where
    S: Clone + Send + Sync + 'static,
{
    let creates = shares.clone();
    let router = router.mount(
        &CREATE,
        move |caught: Caught,
              Path(ws): Path<String>,
              recorder: Recorder,
              IdempotentRequest(reservation): IdempotentRequest,
              ApiJson(request): ApiJson<CreateResultShare>| async move {
            let who = caught_caller(caught).map_err(|e| HttpError(api_error(e)))?;
            let workspace_id = workspace_of(&ws).map_err(HttpError)?;
            // Its own task: a request that is dropped cannot part the commit from the start of the copy.
            tokio::spawn(async move {
                let records = (&recorder, reservation.as_ref());
                creates.create(who, workspace_id, &request, records).await
            })
            .await
            .map_err(|_| HttpError(internal(Cause::new("the share's handler stopped"))))?
        },
    )?;
    let lists = shares.clone();
    let router = router.mount(
        &LIST,
        move |caught: Caught,
              Path(ws): Path<String>,
              RawQuery(raw): RawQuery,
              ApiQuery(query): ApiQuery<ListQuery>| async move {
            let (caller, _) = caught_caller(caught).map_err(|e| HttpError(api_error(e)))?;
            let workspace_id = workspace_of(&ws).map_err(HttpError)?;
            let size = PageSize::new(query.page_size).map_err(HttpError)?.get();
            let filters = page::filters_of(raw.as_deref());
            let at = (size, query.page_token.as_ref(), filters.as_str());
            lists
                .list(caller, workspace_id, query.direction, at)
                .await
                .map(Json)
                .map_err(HttpError)
        },
    )?;
    let gets = shares.clone();
    let router = router.mount(
        &GET_ONE,
        move |caught: Caught, Path((ws, share)): Path<(String, String)>| async move {
            let ((caller, _), workspace_id, share) = on_share(caught, (&ws, &share))?;
            gets.get(caller, workspace_id, share)
                .await
                .map(Json)
                .map_err(HttpError)
        },
    )?;
    let reads = shares.clone();
    let router = router.mount(
        &READ_ROWS,
        move |caught: Caught,
              Path((ws, share)): Path<(String, String)>,
              recorder: Recorder,
              ApiQuery(query): ApiQuery<RowsQuery>| async move {
            let ((caller, _), workspace_id, share) = on_share(caught, (&ws, &share))?;
            reads
                .rows(
                    caller,
                    workspace_id,
                    share,
                    query.page.unwrap_or(1),
                    &recorder,
                )
                .await
                .map_err(HttpError)
        },
    )?;
    let changes = shares.clone();
    let router = router.mount(
        &CHANGE,
        move |caught: Caught,
              Path((ws, share)): Path<(String, String)>,
              recorder: Recorder,
              ApiJson(request): ApiJson<ChangeResultShare>| async move {
            let ((caller, cap), workspace_id, share) = on_share(caught, (&ws, &share))?;
            may_write(&cap)?;
            changes
                .change(caller, workspace_id, share, &request, &recorder)
                .await
                .map(Json)
        },
    )?;
    let ends = shares.clone();
    router.mount(
        &END,
        move |caught: Caught, Path((ws, share)): Path<(String, String)>, recorder: Recorder| async move {
            let ((caller, cap), workspace_id, share) = on_share(caught, (&ws, &share))?;
            may_write(&cap)?;
            ends.end(caller, workspace_id, share, &recorder)
                .await
                .map(|()| StatusCode::NO_CONTENT)
        },
    )
}

impl ResultShares {
    async fn create(
        &self,
        (caller, cap): (Caller, Cap),
        workspace_id: Uuid,
        request: &CreateResultShare,
        (recorder, reservation): (&Recorder, Option<&Reservation>),
    ) -> Result<Response, HttpError> {
        may_write(&cap)?;
        let now = self.clock.now();
        let wanted = Wanted::checked(request, caller.principal_id, now).map_err(HttpError)?;
        // Before any row: a share is accepted only with a place to copy it.
        let permit = self.slots.clone().try_acquire_owned().map_err(|_| {
            HttpError(
                ApiError::new(
                    ErrorCode::Unavailable,
                    "Too many results are being copied. Try again shortly.",
                )
                .with_retry_after(5),
            )
        })?;
        let sharer = Sharer {
            org_id: caller.org_id,
            workspace_id,
            principal: caller.principal_id,
        };
        let ran_at = self.source.ran_at(sharer, wanted.statement).await;

        let tx = self
            .store
            .workspace(sharer.org_id, workspace_id)
            .await
            .map_err(|e| HttpError(store_error(e)))?;
        let mut attempt = Attempt::begin(tx).await?;
        let made = match ran_at {
            Ok(ran_at) => {
                let times = (ran_at.unwrap_or(now), now);
                write(
                    attempt.tx(),
                    sharer,
                    &wanted,
                    times,
                    (recorder, reservation),
                )
                .await
                .map_err(HttpError)
            }
            Err(refused) => Err(refused),
        };
        let statement = StatementId::from_uuid(wanted.statement).to_string();
        let workspace = WorkspaceId::from_uuid(workspace_id).to_string();
        let on = Changed {
            table: RecordTable::Workspace,
            object: Object {
                kind: WorkspaceId::KIND.name,
                id: Some(&workspace),
                name: None,
            },
            changes: &[],
            details: &[("statement_id", &statement)],
            compute_id: None,
        };
        let (answer, made) = attempt.end(recorder, &CREATE, &on, made).await?;

        let copy = Copy {
            sharer,
            statement: wanted.statement,
            share: made.id,
            folder: ShareFolder {
                org_id: sharer.org_id,
                workspace_id,
                volume_id: made.volume_id,
                location: made.location,
                share_id: made.id,
                principal: sharer.principal,
                support_id: new_support_id().to_string(),
            },
        };
        let shares = self.clone();
        tokio::spawn(async move { shares.copy(copy, permit).await });
        Ok(answer.into_response())
    }
}

/// The share, its audit record and the answer a repeat gets, in the caller's transaction.
async fn write(
    tx: &mut TenantTx,
    sharer: Sharer,
    wanted: &Wanted,
    times: (jiff::Timestamp, jiff::Timestamp),
    (recorder, reservation): (&Recorder, Option<&Reservation>),
) -> Result<(StoredAnswer, Made), ApiError> {
    let made = insert(tx, sharer, wanted, times).await?;
    let id = ResultShareId::from_uuid(made.id).to_string();
    let statement = StatementId::from_uuid(wanted.statement).to_string();
    let people = wanted.people.len().to_string();
    let on = Changed {
        table: RecordTable::Workspace,
        object: Object {
            kind: ResultShareId::KIND.name,
            id: Some(&id),
            name: None,
        },
        changes: &[],
        details: &[("statement_id", &statement), ("people", &people)],
        compute_id: None,
    };
    recorder.record(tx, &CREATE, &on).await.map_err(|e| e.0)?;
    let share = shown(tx, sharer, wanted, made.id, times).await?;
    let body = serde_json::to_value(&share)
        .map_err(|_| internal(Cause::new("the share does not serialise")))?;
    let workspace = WorkspaceId::from_uuid(sharer.workspace_id);
    let answer = StoredAnswer::new(StatusCode::ACCEPTED, body)
        .location(format!("/api/v1/w/{workspace}/result-shares/{id}"));
    if reservation.is_some() {
        idempotency::store_answer(tx, reservation, &answer).await?;
    }
    Ok((answer, made))
}
