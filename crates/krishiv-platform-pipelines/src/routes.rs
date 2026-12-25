// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The routes under `/api/v1/w/{ws}/pipelines`.
//!
//! All but the create ask only for the use of the workspace: the handler checks the verb on the pipeline, so that one
//! the caller may not see is not found and not refused.

use axum::Extension;
use axum::body::Bytes;
use axum::extract::{Path, RawQuery};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use krishiv_platform_api::audited::Recorder;
use krishiv_platform_api::idempotency::IdempotentRequest;
use krishiv_platform_api::openapi::{Answer, Doc, QueryParam, page_of, schema};
use krishiv_platform_api::{
    ApiJson, ApiQuery, ApiRouter, Audit, Caller, Credential, ETag, HttpError, IfMatch, Method,
    MountError, RouteEntry, VersionField,
};

use crate::api::{CreatePipeline, PatchPipeline, Pipeline, PipelineVersion};
use crate::checks::{signed_in, workspace_of};
use crate::pipelines::{ListQuery, PageQuery, Pipelines};
use crate::record::By;

const WORKSPACE_USE: Credential = Credential::Needs {
    verb: "use",
    resource_kind: "workspace",
};

/// The most bytes of a body with files: 10 MiB of text, with room for what JSON escapes in it.
const FILES_BODY: usize = 24 * 1024 * 1024;

pub(crate) static LIST: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/pipelines",
    WORKSPACE_USE,
    Audit::ReadNotRecorded,
)
.phase(2)
.lists(&["created_at, newest first", "id"])
.query(&[
    QueryParam::optional(
        "owner",
        "Only pipelines of this owner: a `usr_…` or `sp_…` id, or `me`.",
    ),
    QueryParam::optional(
        "deleted",
        "`true` for the deleted pipelines in place of the others.",
    ),
])
.doc(Doc {
    operation_id: "list_pipelines",
    summary: "List the pipelines the caller may read",
    request: None,
    answers: &[Answer::json(
        200,
        "A page of pipelines.",
        page_of::<Pipeline>,
    )],
});

pub(crate) static CREATE: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/w/{ws}/pipelines",
    Credential::Needs {
        verb: "create",
        resource_kind: "pipeline",
    },
    Audit::Action("pipeline.create"),
)
.phase(2)
.body_limit(FILES_BODY)
.doc(Doc {
    operation_id: "create_pipeline",
    summary: "Create a pipeline from its files, or from an example project",
    request: Some(schema::<CreatePipeline>),
    answers: &[Answer::json(201, "The pipeline.", schema::<Pipeline>)],
});

pub(crate) static GET: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/pipelines/{pipeline}",
    WORKSPACE_USE,
    Audit::ReadNotRecorded,
)
.phase(2)
.versioned(VersionField::Version)
.doc(Doc {
    operation_id: "get_pipeline",
    summary: "Get a pipeline by its id or name",
    request: None,
    answers: &[Answer::json(200, "The pipeline.", schema::<Pipeline>)],
});

pub(crate) static PATCH: RouteEntry = RouteEntry::new(
    Method::Patch,
    "/api/v1/w/{ws}/pipelines/{pipeline}",
    WORKSPACE_USE,
    Audit::Action("pipeline.update"),
)
.phase(2)
.body_limit(FILES_BODY)
.versioned(VersionField::Version)
.doc(Doc {
    operation_id: "update_pipeline",
    summary: "Change a pipeline's name or description, or save its files as a new version",
    request: Some(schema::<PatchPipeline>),
    answers: &[Answer::json(200, "The pipeline.", schema::<Pipeline>)],
});

pub(crate) static DELETE: RouteEntry = RouteEntry::new(
    Method::Delete,
    "/api/v1/w/{ws}/pipelines/{pipeline}",
    WORKSPACE_USE,
    Audit::Action("pipeline.delete"),
)
.phase(2)
.versioned(VersionField::Version)
.doc(Doc {
    operation_id: "delete_pipeline",
    summary: "Delete a pipeline; its tables, files and folder stay",
    request: None,
    answers: &[Answer::empty(204, "Deleted.")],
});

pub(crate) static UNDELETE: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/w/{ws}/pipelines/{pipeline}:undelete",
    WORKSPACE_USE,
    Audit::Action("pipeline.undelete"),
)
.phase(2)
.doc(Doc {
    operation_id: "undelete_pipeline",
    summary: "Bring a deleted pipeline back, by its id",
    request: None,
    answers: &[Answer::json(200, "The pipeline.", schema::<Pipeline>)],
});

pub(crate) static VERSIONS: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/pipelines/{pipeline}/versions",
    WORKSPACE_USE,
    Audit::ReadNotRecorded,
)
.phase(2)
.lists(&["number, newest first", "id"])
.doc(Doc {
    operation_id: "list_pipeline_versions",
    summary: "List the versions of a pipeline's files",
    request: None,
    answers: &[Answer::json(
        200,
        "A page of versions.",
        page_of::<PipelineVersion>,
    )],
});

pub(crate) static VERSION: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/pipelines/{pipeline}/versions/{number}",
    WORKSPACE_USE,
    Audit::ReadNotRecorded,
)
.phase(2)
.doc(Doc {
    operation_id: "get_pipeline_version",
    summary: "Get one version, with its files for a caller who may change the pipeline",
    request: None,
    answers: &[Answer::json(200, "The version.", schema::<PipelineVersion>)],
});

/// The routes of this crate.
#[must_use]
pub fn entries() -> Vec<&'static RouteEntry> {
    vec![
        &LIST, &CREATE, &GET, &PATCH, &DELETE, &UNDELETE, &VERSIONS, &VERSION,
    ]
}

fn with_etag(pipeline: Pipeline) -> Response {
    (ETag(pipeline.version), ApiJson(pipeline)).into_response()
}

/// Mounts the routes of `pipelines`.
///
/// # Errors
/// [`MountError`] as [`ApiRouter::mount`].
#[expect(
    clippy::too_many_lines,
    reason = "one closure per route, each a few lines"
)]
pub fn mount<S>(router: ApiRouter<S>, pipelines: &Pipelines) -> Result<ApiRouter<S>, MountError>
where
    S: Clone + Send + Sync + 'static,
{
    let (list, create, get, patch) = (
        pipelines.clone(),
        pipelines.clone(),
        pipelines.clone(),
        pipelines.clone(),
    );
    let (delete, undelete, versions, version) = (
        pipelines.clone(),
        pipelines.clone(),
        pipelines.clone(),
        pipelines.clone(),
    );
    router
        .mount(
            &LIST,
            move |caller: Option<Extension<Caller>>,
                  Path(ws): Path<String>,
                  RawQuery(raw): RawQuery,
                  ApiQuery(query): ApiQuery<ListQuery>| async move {
                let caller = signed_in(caller).map_err(HttpError)?;
                let ws = workspace_of(&ws).map_err(HttpError)?;
                list.list(&caller, ws, &query, raw.as_deref())
                    .await
                    .map(|page| ApiJson(page).into_response())
                    .map_err(HttpError)
            },
        )?
        .mount(
            &CREATE,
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
            &GET,
            move |caller: Option<Extension<Caller>>,
                  Path((ws, pipeline)): Path<(String, String)>| async move {
                let caller = signed_in(caller).map_err(HttpError)?;
                let ws = workspace_of(&ws).map_err(HttpError)?;
                get.get(&caller, ws, &pipeline)
                    .await
                    .map(with_etag)
                    .map_err(HttpError)
            },
        )?
        .mount(
            &PATCH,
            move |caller: Option<Extension<Caller>>,
                  recorder: Recorder,
                  Path((ws, pipeline)): Path<(String, String)>,
                  if_match: IfMatch,
                  body: Bytes| async move {
                let by = By::of(caller, recorder).map_err(HttpError)?;
                let ws = workspace_of(&ws).map_err(HttpError)?;
                patch
                    .patch(by, ws, &pipeline, &if_match, &body)
                    .await
                    .map(with_etag)
                    .map_err(HttpError)
            },
        )?
        .mount(
            &DELETE,
            move |caller: Option<Extension<Caller>>,
                  recorder: Recorder,
                  Path((ws, pipeline)): Path<(String, String)>,
                  if_match: IfMatch| async move {
                let by = By::of(caller, recorder).map_err(HttpError)?;
                let ws = workspace_of(&ws).map_err(HttpError)?;
                delete
                    .delete(by, ws, &pipeline, &if_match)
                    .await
                    .map(|()| StatusCode::NO_CONTENT.into_response())
                    .map_err(HttpError)
            },
        )?
        .mount(
            &UNDELETE,
            move |caller: Option<Extension<Caller>>,
                  recorder: Recorder,
                  Path((ws, pipeline)): Path<(String, String)>,
                  IdempotentRequest(reservation): IdempotentRequest| async move {
                let by = By::of(caller, recorder).map_err(HttpError)?;
                let ws = workspace_of(&ws).map_err(HttpError)?;
                undelete
                    .undelete(by, ws, &pipeline, reservation)
                    .await
                    .map_err(HttpError)
            },
        )?
        .mount(
            &VERSIONS,
            move |caller: Option<Extension<Caller>>,
                  Path((ws, pipeline)): Path<(String, String)>,
                  RawQuery(raw): RawQuery,
                  ApiQuery(query): ApiQuery<PageQuery>| async move {
                let caller = signed_in(caller).map_err(HttpError)?;
                let ws = workspace_of(&ws).map_err(HttpError)?;
                versions
                    .versions(&caller, ws, &pipeline, &query, raw.as_deref())
                    .await
                    .map(|page| ApiJson(page).into_response())
                    .map_err(HttpError)
            },
        )?
        .mount(
            &VERSION,
            move |caller: Option<Extension<Caller>>,
                  Path((ws, pipeline, number)): Path<(String, String, String)>| async move {
                let caller = signed_in(caller).map_err(HttpError)?;
                let ws = workspace_of(&ws).map_err(HttpError)?;
                version
                    .version(&caller, ws, &pipeline, &number)
                    .await
                    .map(|version| ApiJson(version).into_response())
                    .map_err(HttpError)
            },
        )
}
