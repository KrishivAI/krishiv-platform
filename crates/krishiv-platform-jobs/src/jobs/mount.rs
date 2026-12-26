// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Mounts the job routes: what each takes from its request and answers.

use axum::Extension;
use axum::body::Bytes;
use axum::extract::{Path, RawQuery};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use krishiv_platform_api::audited::Recorder;
use krishiv_platform_api::idempotency::IdempotentRequest;
use krishiv_platform_api::{ApiJson, ApiQuery, ApiRouter, Caller, HttpError, IfMatch, MountError};

use super::{
    CREATE_JOB, DELETE_JOB, DeleteQuery, GET_JOB, Jobs, LIST_JOBS, LIST_VERSIONS, ListQuery,
    PATCH_JOB, PageQuery, signed_in, with_etag, workspace_of,
};
use crate::record::By;

/// Mounts the job routes.
///
/// # Errors
/// [`MountError`] as [`ApiRouter::mount`].
pub fn mount_jobs<S>(router: ApiRouter<S>, jobs: &Jobs) -> Result<ApiRouter<S>, MountError>
where
    S: Clone + Send + Sync + 'static,
{
    let (list, create, get, patch, delete, versions) = (
        jobs.clone(),
        jobs.clone(),
        jobs.clone(),
        jobs.clone(),
        jobs.clone(),
        jobs.clone(),
    );
    router
        .mount(
            &LIST_JOBS,
            move |caller: Option<Extension<Caller>>,
                  Path(ws): Path<String>,
                  RawQuery(raw): RawQuery,
                  ApiQuery(query): ApiQuery<ListQuery>| async move {
                let caller = signed_in(caller).map_err(HttpError)?;
                let ws = workspace_of(&ws).map_err(HttpError)?;
                list.list(caller, ws, &query, raw.as_deref())
                    .await
                    .map(|page| ApiJson(page).into_response())
                    .map_err(HttpError)
            },
        )?
        .mount(
            &CREATE_JOB,
            move |caller: Option<Extension<Caller>>,
                  recorder: Recorder,
                  Path(ws): Path<String>,
                  IdempotentRequest(reservation): IdempotentRequest,
                  body: Bytes| async move {
                let by = By::of(caller, recorder).map_err(HttpError)?;
                let ws = workspace_of(&ws).map_err(HttpError)?;
                create
                    .create(by, ws, &body, reservation)
                    .await
                    .map_err(HttpError)
            },
        )?
        .mount(
            &GET_JOB,
            move |caller: Option<Extension<Caller>>, Path((ws, job)): Path<(String, String)>| async move {
                let caller = signed_in(caller).map_err(HttpError)?;
                let ws = workspace_of(&ws).map_err(HttpError)?;
                get.get(caller, ws, &job)
                    .await
                    .map(with_etag)
                    .map_err(HttpError)
            },
        )?
        .mount(
            &PATCH_JOB,
            move |caller: Option<Extension<Caller>>,
                  recorder: Recorder,
                  Path((ws, job)): Path<(String, String)>,
                  if_match: IfMatch,
                  body: Bytes| async move {
                let by = By::of(caller, recorder).map_err(HttpError)?;
                let ws = workspace_of(&ws).map_err(HttpError)?;
                patch
                    .patch(by, ws, &job, &if_match, &body)
                    .await
                    .map(with_etag)
                    .map_err(HttpError)
            },
        )?
        .mount(
            &DELETE_JOB,
            move |caller: Option<Extension<Caller>>,
                  recorder: Recorder,
                  Path((ws, job)): Path<(String, String)>,
                  ApiQuery(query): ApiQuery<DeleteQuery>,
                  if_match: IfMatch| async move {
                let by = By::of(caller, recorder).map_err(HttpError)?;
                let ws = workspace_of(&ws).map_err(HttpError)?;
                delete
                    .delete(by, ws, &job, &if_match, query.cancel_runs)
                    .await
                    .map(|()| StatusCode::NO_CONTENT.into_response())
                    .map_err(HttpError)
            },
        )?
        .mount(
            &LIST_VERSIONS,
            move |caller: Option<Extension<Caller>>,
                  Path((ws, job)): Path<(String, String)>,
                  RawQuery(raw): RawQuery,
                  ApiQuery(query): ApiQuery<PageQuery>| async move {
                let caller = signed_in(caller).map_err(HttpError)?;
                let ws = workspace_of(&ws).map_err(HttpError)?;
                versions
                    .versions(caller, ws, &job, &query, raw.as_deref())
                    .await
                    .map(|page| ApiJson(page).into_response())
                    .map_err(HttpError)
            },
        )
}
