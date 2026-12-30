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
use krishiv_platform_api::openapi::{Answer, Doc, QueryParam, page_of, request_schema, schema};
use krishiv_platform_api::operation::Operation;
use krishiv_platform_api::{
    ApiJson, ApiQuery, ApiRouter, Audit, Caller, Credential, ETag, HttpError, IfMatch, Method,
    MountError, RouteEntry, VersionField,
};
use krishiv_platform_types::ApiError;
use krishiv_platform_types::log::Cause;

use crate::api::{
    CopyPipeline, CreatePipeline, DeployPipeline, PatchPipeline, Pipeline, PipelineChanges,
    PipelineDiff, PipelineEvent, PipelineGraph, PipelinePlan, PipelineRun, PipelineTriggers,
    PipelineVersion, RunPipeline, SetPipelineTriggers, StoppedRuns,
};
use crate::checks::{internal, object_body, signed_in, workspace_of};
use crate::dataset_pages::{DatasetRefreshEntry, DatasetState, DatasetUsage, UsageQuery};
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
        "q",
        "Only pipelines with this text in their name, in any case: 1 to 320 characters.",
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

pub(crate) static COPIES: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/pipelines/{pipeline}/copies",
    WORKSPACE_USE,
    Audit::ReadNotRecorded,
)
.phase(2)
.lists(&["created_at, newest first", "id"])
.doc(Doc {
    operation_id: "list_pipeline_copies",
    summary: "List the copies of a pipeline that you may see",
    request: None,
    answers: &[Answer::json(200, "A page of copies.", page_of::<Pipeline>)],
});

pub(crate) static DIFF: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/pipelines/{pipeline}/diff",
    WORKSPACE_USE,
    Audit::ReadNotRecorded,
)
.phase(2)
.doc(Doc {
    operation_id: "diff_pipeline_copy",
    summary: "Compare what a copy built with production, for the datasets that you may read",
    request: None,
    answers: &[Answer::json(
        200,
        "The differences.",
        schema::<PipelineDiff>,
    )],
});

pub(crate) static COPY: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/w/{ws}/pipelines/{pipeline}:copy",
    Credential::Needs {
        verb: "create",
        resource_kind: "pipeline",
    },
    Audit::Action("pipeline.copy"),
)
.phase(2)
.doc(Doc {
    operation_id: "copy_pipeline",
    summary: "Make your own copy of a pipeline, to try a change on it",
    request: Some(schema::<CopyPipeline>),
    answers: &[
        Answer::json(200, "The copy you have already.", schema::<Pipeline>),
        Answer::json(
            202,
            "The operation that builds the copy.",
            schema::<Operation>,
        ),
    ],
});

pub(crate) static EXTEND: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/w/{ws}/pipelines/{pipeline}:extend",
    WORKSPACE_USE,
    Audit::Action("pipeline.copy_extend"),
)
.phase(2)
.doc(Doc {
    operation_id: "extend_pipeline_copy",
    summary: "Keep a copy 14 days longer, at most 90 days after it was made",
    request: None,
    answers: &[Answer::json(200, "The copy.", schema::<Pipeline>)],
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

pub(crate) static VALIDATE: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/w/{ws}/pipelines/{pipeline}:validate",
    WORKSPACE_USE,
    Audit::Action("pipeline.validate"),
)
.phase(2)
.doc(Doc {
    operation_id: "validate_pipeline",
    summary: "Check the newest version against the engine, without changing a table",
    request: None,
    answers: &[
        Answer::json(
            200,
            "What a deploy of the version would do.",
            schema::<PipelinePlan>,
        ),
        Answer::empty(
            422,
            "The files make no graph, or one this release does not run. With the class \
             `KRISHIV_PIPELINE_GRAPH_INVALID`, `details.problems` lists what is wrong: each has a `message` and, where \
             known, `class`, `file`, `line` and `column` (both from 1) and `dataset`.",
        ),
    ],
});

pub(crate) static DEPLOY: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/w/{ws}/pipelines/{pipeline}:deploy",
    WORKSPACE_USE,
    Audit::Action("pipeline.deploy"),
)
.phase(2)
.doc(Doc {
    operation_id: "deploy_pipeline",
    summary: "Deploy the newest version of a pipeline",
    request: Some(schema::<DeployPipeline>),
    answers: &[Answer::json(
        200,
        "The deployed version.",
        schema::<PipelineVersion>,
    )],
});

pub(crate) static RESUME_DEPLOY: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/w/{ws}/pipelines/{pipeline}:resume-deploy",
    WORKSPACE_USE,
    Audit::Action("pipeline.deploy"),
)
.phase(2)
.doc(Doc {
    operation_id: "resume_pipeline_deploy",
    summary: "Finish a deploy that the engine has and that stopped after it",
    request: None,
    answers: &[Answer::json(
        200,
        "The deployed version.",
        schema::<PipelineVersion>,
    )],
});

pub(crate) static RUN: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/w/{ws}/pipelines/{pipeline}:run",
    WORKSPACE_USE,
    Audit::Action("pipeline.run"),
)
.phase(2)
.doc(Doc {
    operation_id: "run_pipeline",
    summary: "Run the deployed version. While a run waits, asking again adds to that one",
    request: Some(schema::<RunPipeline>),
    answers: &[Answer::json(
        202,
        "The run that will do it.",
        schema::<PipelineRun>,
    )],
});

pub(crate) static STOP: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/w/{ws}/pipelines/{pipeline}:stop",
    WORKSPACE_USE,
    Audit::Action("pipeline.stop"),
)
.phase(2)
.doc(Doc {
    operation_id: "stop_pipeline",
    summary: "Stop the run under way after the dataset it is at, and cancel the one that waits",
    request: None,
    answers: &[Answer::json(
        200,
        "The runs it stops. None when nothing ran.",
        schema::<StoppedRuns>,
    )],
});

pub(crate) static PAUSE: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/w/{ws}/pipelines/{pipeline}:pause",
    WORKSPACE_USE,
    Audit::Action("pipeline.pause"),
)
.phase(2)
.doc(Doc {
    operation_id: "pause_pipeline",
    summary: "Start no more runs, and cancel the one that waits. The run under way goes to its end",
    request: None,
    answers: &[Answer::json(
        200,
        "The paused pipeline.",
        schema::<Pipeline>,
    )],
});

pub(crate) static RESUME: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/w/{ws}/pipelines/{pipeline}:resume",
    WORKSPACE_USE,
    Audit::Action("pipeline.resume"),
)
.phase(2)
.doc(Doc {
    operation_id: "resume_pipeline",
    summary: "Let a paused pipeline run again. It starts no run by itself",
    request: None,
    answers: &[Answer::json(200, "The pipeline.", schema::<Pipeline>)],
});

pub(crate) static TRIGGERS: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/pipelines/{pipeline}/triggers",
    WORKSPACE_USE,
    Audit::ReadNotRecorded,
)
.phase(2)
.doc(Doc {
    operation_id: "get_pipeline_triggers",
    summary: "What starts runs of a pipeline besides a person",
    request: None,
    answers: &[Answer::json(
        200,
        "Its triggers.",
        schema::<PipelineTriggers>,
    )],
});

pub(crate) static SET_TRIGGERS: RouteEntry = RouteEntry::new(
    Method::Put,
    "/api/v1/w/{ws}/pipelines/{pipeline}/triggers",
    WORKSPACE_USE,
    Audit::Action("pipeline.update"),
)
.phase(2)
.doc(Doc {
    operation_id: "set_pipeline_triggers",
    summary: "Replace what starts runs of a pipeline. Its runs use the rights of the pipeline's owner",
    request: Some(request_schema::<SetPipelineTriggers>),
    answers: &[Answer::json(
        200,
        "Its triggers from now on.",
        schema::<PipelineTriggers>,
    )],
});

pub(crate) static UPDATES: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/pipelines/{pipeline}/updates",
    WORKSPACE_USE,
    Audit::ReadNotRecorded,
)
.phase(2)
.lists(&["queued_at, newest first", "id"])
.doc(Doc {
    operation_id: "list_pipeline_updates",
    summary: "List the runs of a pipeline",
    request: None,
    answers: &[Answer::json(200, "A page of runs.", page_of::<PipelineRun>)],
});

pub(crate) static UPDATE: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/pipelines/{pipeline}/updates/{update}",
    WORKSPACE_USE,
    Audit::ReadNotRecorded,
)
.phase(2)
.doc(Doc {
    operation_id: "get_pipeline_update",
    summary: "Read a run and what became of its datasets",
    request: None,
    answers: &[Answer::json(200, "The run.", schema::<PipelineRun>)],
});

pub(crate) static DATASET_STATE: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/datasets/{full_name}/state",
    WORKSPACE_USE,
    Audit::ReadNotRecorded,
)
.phase(2)
.doc(Doc {
    operation_id: "get_dataset_state",
    summary: "Get how a materialized view or a streaming table stands",
    request: None,
    answers: &[Answer::json(200, "How it stands.", schema::<DatasetState>)],
});

pub(crate) static DATASET_REFRESHES: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/datasets/{full_name}/refreshes",
    WORKSPACE_USE,
    Audit::ReadNotRecorded,
)
.phase(2)
.lists(&["queued_at, newest first", "id"])
.doc(Doc {
    operation_id: "list_dataset_refreshes",
    summary: "List the refreshes of a materialized view or a streaming table of the last 30 days",
    request: None,
    answers: &[Answer::json(
        200,
        "A page of refreshes.",
        page_of::<DatasetRefreshEntry>,
    )],
});

pub(crate) static DATASET_REFRESH: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/datasets/{full_name}/refreshes/{refresh}",
    WORKSPACE_USE,
    Audit::ReadNotRecorded,
)
.phase(2)
.doc(Doc {
    operation_id: "get_dataset_refresh",
    summary: "Get one refresh of a materialized view or a streaming table",
    request: None,
    answers: &[Answer::json(
        200,
        "The refresh.",
        schema::<DatasetRefreshEntry>,
    )],
});

pub(crate) static DATASET_USAGE: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/datasets/{full_name}/usage",
    WORKSPACE_USE,
    Audit::ReadNotRecorded,
)
.phase(2)
.query(&[QueryParam::optional("days", "integer")])
.doc(Doc {
    operation_id: "get_dataset_usage",
    summary: "Get the daily use of a materialized view or a streaming table",
    request: None,
    answers: &[Answer::json(
        200,
        "The days that are known.",
        schema::<DatasetUsage>,
    )],
});

pub(crate) static PLAN: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/pipelines/{pipeline}/plan",
    WORKSPACE_USE,
    Audit::ReadNotRecorded,
)
.phase(2)
.doc(Doc {
    operation_id: "get_pipeline_plan",
    summary: "Compare the newest version with the deployed one, without asking the engine",
    request: None,
    answers: &[Answer::json(
        200,
        "What changed since the deployed version.",
        schema::<PipelineChanges>,
    )],
});

pub(crate) static EVENTS: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/pipelines/{pipeline}/events",
    WORKSPACE_USE,
    Audit::ReadNotRecorded,
)
.phase(2)
.lists(&["at, newest first", "run", "seq", "id"])
.doc(Doc {
    operation_id: "list_pipeline_events",
    summary: "List what happened in the runs of a pipeline in the last 30 days",
    request: None,
    answers: &[Answer::json(
        200,
        "A page of events.",
        page_of::<PipelineEvent>,
    )],
});

pub(crate) static GRAPH: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/pipelines/{pipeline}/graph",
    WORKSPACE_USE,
    Audit::ReadNotRecorded,
)
.phase(2)
.doc(Doc {
    operation_id: "get_pipeline_graph",
    summary: "Read the graph of the deployed version",
    request: None,
    answers: &[Answer::json(200, "The graph.", schema::<PipelineGraph>)],
});

/// The routes of this crate.
#[must_use]
pub fn entries() -> Vec<&'static RouteEntry> {
    vec![
        &LIST,
        &CREATE,
        &GET,
        &PATCH,
        &DELETE,
        &UNDELETE,
        &COPIES,
        &DIFF,
        &COPY,
        &EXTEND,
        &VERSIONS,
        &VERSION,
        &VALIDATE,
        &DEPLOY,
        &RESUME_DEPLOY,
        &PLAN,
        &RUN,
        &STOP,
        &TRIGGERS,
        &SET_TRIGGERS,
        &PAUSE,
        &RESUME,
        &UPDATES,
        &UPDATE,
        &DATASET_STATE,
        &DATASET_REFRESHES,
        &DATASET_REFRESH,
        &DATASET_USAGE,
        &EVENTS,
        &GRAPH,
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
    let (run, stop, updates, update) = (
        pipelines.clone(),
        pipelines.clone(),
        pipelines.clone(),
        pipelines.clone(),
    );
    let (events, graph) = (pipelines.clone(), pipelines.clone());
    let (pause, unpause) = (pipelines.clone(), pipelines.clone());
    let (triggers, set_triggers) = (pipelines.clone(), pipelines.clone());
    let (validate, deploy, resume, plan) = (
        pipelines.clone(),
        pipelines.clone(),
        pipelines.clone(),
        pipelines.clone(),
    );
    let (copies, copy, extend) = (pipelines.clone(), pipelines.clone(), pipelines.clone());
    let diff = pipelines.clone();
    mount_datasets(router, pipelines)?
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
            &COPIES,
            move |caller: Option<Extension<Caller>>,
                  Path((ws, pipeline)): Path<(String, String)>,
                  RawQuery(raw): RawQuery,
                  ApiQuery(query): ApiQuery<PageQuery>| async move {
                let caller = signed_in(caller).map_err(HttpError)?;
                let ws = workspace_of(&ws).map_err(HttpError)?;
                copies
                    .copies(&caller, ws, &pipeline, &query, raw.as_deref())
                    .await
                    .map(|page| ApiJson(page).into_response())
                    .map_err(HttpError)
            },
        )?
        .mount(
            &DIFF,
            move |caller: Option<Extension<Caller>>,
                  Path((ws, pipeline)): Path<(String, String)>| async move {
                let caller = signed_in(caller).map_err(HttpError)?;
                let ws = workspace_of(&ws).map_err(HttpError)?;
                diff.diff(&caller, ws, &pipeline)
                    .await
                    .map(|found| ApiJson(found).into_response())
                    .map_err(HttpError)
            },
        )?
        .mount(
            &COPY,
            move |caller: Option<Extension<Caller>>,
                  recorder: Recorder,
                  Path((ws, pipeline)): Path<(String, String)>,
                  IdempotentRequest(reservation): IdempotentRequest,
                  body: Bytes| async move {
                let by = By::of(caller, recorder).map_err(HttpError)?;
                let ws = workspace_of(&ws).map_err(HttpError)?;
                let ask: CopyPipeline = object_body(&body, "a copy").map_err(HttpError)?;
                to_the_end(copy.copy(by, ws, pipeline, ask, reservation)).await
            },
        )?
        .mount(
            &EXTEND,
            move |caller: Option<Extension<Caller>>,
                  recorder: Recorder,
                  Path((ws, pipeline)): Path<(String, String)>,
                  IdempotentRequest(reservation): IdempotentRequest| async move {
                let by = By::of(caller, recorder).map_err(HttpError)?;
                let ws = workspace_of(&ws).map_err(HttpError)?;
                extend
                    .extend(by, ws, &pipeline, reservation)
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
        )?
        .mount(
            &VALIDATE,
            move |caller: Option<Extension<Caller>>,
                  recorder: Recorder,
                  Path((ws, pipeline)): Path<(String, String)>,
                  IdempotentRequest(reservation): IdempotentRequest| async move {
                let by = By::of(caller, recorder).map_err(HttpError)?;
                let ws = workspace_of(&ws).map_err(HttpError)?;
                to_the_end(validate.validate(by, ws, pipeline, reservation)).await
            },
        )?
        .mount(
            &DEPLOY,
            move |caller: Option<Extension<Caller>>,
                  recorder: Recorder,
                  Path((ws, pipeline)): Path<(String, String)>,
                  IdempotentRequest(reservation): IdempotentRequest,
                  body: Bytes| async move {
                let by = By::of(caller, recorder).map_err(HttpError)?;
                let ws = workspace_of(&ws).map_err(HttpError)?;
                let ask: DeployPipeline = object_body(&body, "a deploy").map_err(HttpError)?;
                to_the_end(deploy.deploy(by, ws, pipeline, ask, reservation)).await
            },
        )?
        .mount(
            &RESUME_DEPLOY,
            move |caller: Option<Extension<Caller>>,
                  recorder: Recorder,
                  Path((ws, pipeline)): Path<(String, String)>,
                  IdempotentRequest(reservation): IdempotentRequest| async move {
                let by = By::of(caller, recorder).map_err(HttpError)?;
                let ws = workspace_of(&ws).map_err(HttpError)?;
                to_the_end(resume.resume_deploy(by, ws, pipeline, reservation)).await
            },
        )?
        .mount(
            &PLAN,
            move |caller: Option<Extension<Caller>>,
                  Path((ws, pipeline)): Path<(String, String)>| async move {
                let caller = signed_in(caller).map_err(HttpError)?;
                let ws = workspace_of(&ws).map_err(HttpError)?;
                plan.changes(&caller, ws, &pipeline)
                    .await
                    .map(|changes| ApiJson(changes).into_response())
                    .map_err(HttpError)
            },
        )?
        .mount(
            &RUN,
            move |caller: Option<Extension<Caller>>,
                  recorder: Recorder,
                  Path((ws, pipeline)): Path<(String, String)>,
                  IdempotentRequest(reservation): IdempotentRequest,
                  body: Bytes| async move {
                let by = By::of(caller, recorder).map_err(HttpError)?;
                let ws = workspace_of(&ws).map_err(HttpError)?;
                run.run(by, ws, &pipeline, &body, reservation)
                    .await
                    .map_err(HttpError)
            },
        )?
        .mount(
            &STOP,
            move |caller: Option<Extension<Caller>>,
                  recorder: Recorder,
                  Path((ws, pipeline)): Path<(String, String)>,
                  IdempotentRequest(reservation): IdempotentRequest| async move {
                let by = By::of(caller, recorder).map_err(HttpError)?;
                let ws = workspace_of(&ws).map_err(HttpError)?;
                stop.stop(by, ws, &pipeline, reservation)
                    .await
                    .map_err(HttpError)
            },
        )?
        .mount(
            &TRIGGERS,
            move |caller: Option<Extension<Caller>>,
                  Path((ws, pipeline)): Path<(String, String)>| async move {
                let caller = signed_in(caller).map_err(HttpError)?;
                let ws = workspace_of(&ws).map_err(HttpError)?;
                triggers
                    .triggers(&caller, ws, &pipeline)
                    .await
                    .map(|found| ApiJson(found).into_response())
                    .map_err(HttpError)
            },
        )?
        .mount(
            &SET_TRIGGERS,
            move |caller: Option<Extension<Caller>>,
                  recorder: Recorder,
                  Path((ws, pipeline)): Path<(String, String)>,
                  IdempotentRequest(reservation): IdempotentRequest,
                  body: Bytes| async move {
                let by = By::of(caller, recorder).map_err(HttpError)?;
                let ws = workspace_of(&ws).map_err(HttpError)?;
                set_triggers
                    .set_triggers(by, ws, &pipeline, &body, reservation)
                    .await
                    .map_err(HttpError)
            },
        )?
        .mount(
            &PAUSE,
            move |caller: Option<Extension<Caller>>,
                  recorder: Recorder,
                  Path((ws, pipeline)): Path<(String, String)>,
                  IdempotentRequest(reservation): IdempotentRequest| async move {
                let by = By::of(caller, recorder).map_err(HttpError)?;
                let ws = workspace_of(&ws).map_err(HttpError)?;
                pause
                    .set_paused(by, ws, &pipeline, true, reservation)
                    .await
                    .map_err(HttpError)
            },
        )?
        .mount(
            &RESUME,
            move |caller: Option<Extension<Caller>>,
                  recorder: Recorder,
                  Path((ws, pipeline)): Path<(String, String)>,
                  IdempotentRequest(reservation): IdempotentRequest| async move {
                let by = By::of(caller, recorder).map_err(HttpError)?;
                let ws = workspace_of(&ws).map_err(HttpError)?;
                unpause
                    .set_paused(by, ws, &pipeline, false, reservation)
                    .await
                    .map_err(HttpError)
            },
        )?
        .mount(
            &UPDATES,
            move |caller: Option<Extension<Caller>>,
                  Path((ws, pipeline)): Path<(String, String)>,
                  RawQuery(raw): RawQuery,
                  ApiQuery(query): ApiQuery<PageQuery>| async move {
                let caller = signed_in(caller).map_err(HttpError)?;
                let ws = workspace_of(&ws).map_err(HttpError)?;
                updates
                    .updates(&caller, ws, &pipeline, &query, raw.as_deref())
                    .await
                    .map(|page| ApiJson(page).into_response())
                    .map_err(HttpError)
            },
        )?
        .mount(
            &UPDATE,
            move |caller: Option<Extension<Caller>>,
                  Path((ws, pipeline, id)): Path<(String, String, String)>| async move {
                let caller = signed_in(caller).map_err(HttpError)?;
                let ws = workspace_of(&ws).map_err(HttpError)?;
                update
                    .update(&caller, ws, &pipeline, &id)
                    .await
                    .map(|run| ApiJson(run).into_response())
                    .map_err(HttpError)
            },
        )?
        .mount(
            &EVENTS,
            move |caller: Option<Extension<Caller>>,
                  Path((ws, pipeline)): Path<(String, String)>,
                  RawQuery(raw): RawQuery,
                  ApiQuery(query): ApiQuery<PageQuery>| async move {
                let caller = signed_in(caller).map_err(HttpError)?;
                let ws = workspace_of(&ws).map_err(HttpError)?;
                events
                    .events(&caller, ws, &pipeline, &query, raw.as_deref())
                    .await
                    .map(|page| ApiJson(page).into_response())
                    .map_err(HttpError)
            },
        )?
        .mount(
            &GRAPH,
            move |caller: Option<Extension<Caller>>,
                  Path((ws, pipeline)): Path<(String, String)>| async move {
                let caller = signed_in(caller).map_err(HttpError)?;
                let ws = workspace_of(&ws).map_err(HttpError)?;
                graph
                    .graph(&caller, ws, &pipeline)
                    .await
                    .map(|graph| ApiJson(graph).into_response())
                    .map_err(HttpError)
            },
        )
}

/// Mounts the routes of a dataset by its own name.
fn mount_datasets<S>(
    router: ApiRouter<S>,
    pipelines: &Pipelines,
) -> Result<ApiRouter<S>, MountError>
where
    S: Clone + Send + Sync + 'static,
{
    let (state, refreshes, refresh, usage) = (
        pipelines.clone(),
        pipelines.clone(),
        pipelines.clone(),
        pipelines.clone(),
    );
    router
        .mount(
            &DATASET_STATE,
            move |caller: Option<Extension<Caller>>,
                  Path((ws, name)): Path<(String, String)>| async move {
                let caller = signed_in(caller).map_err(HttpError)?;
                let ws = workspace_of(&ws).map_err(HttpError)?;
                state
                    .dataset_state(&caller, ws, &name)
                    .await
                    .map(|state| ApiJson(state).into_response())
                    .map_err(HttpError)
            },
        )?
        .mount(
            &DATASET_REFRESHES,
            move |caller: Option<Extension<Caller>>,
                  Path((ws, name)): Path<(String, String)>,
                  RawQuery(raw): RawQuery,
                  ApiQuery(query): ApiQuery<PageQuery>| async move {
                let caller = signed_in(caller).map_err(HttpError)?;
                let ws = workspace_of(&ws).map_err(HttpError)?;
                refreshes
                    .dataset_refreshes(&caller, ws, &name, &query, raw.as_deref())
                    .await
                    .map(|page| ApiJson(page).into_response())
                    .map_err(HttpError)
            },
        )?
        .mount(
            &DATASET_REFRESH,
            move |caller: Option<Extension<Caller>>,
                  Path((ws, name, id)): Path<(String, String, String)>| async move {
                let caller = signed_in(caller).map_err(HttpError)?;
                let ws = workspace_of(&ws).map_err(HttpError)?;
                refresh
                    .dataset_refresh(&caller, ws, &name, &id)
                    .await
                    .map(|refresh| ApiJson(refresh).into_response())
                    .map_err(HttpError)
            },
        )?
        .mount(
            &DATASET_USAGE,
            move |caller: Option<Extension<Caller>>,
                  Path((ws, name)): Path<(String, String)>,
                  ApiQuery(query): ApiQuery<UsageQuery>| async move {
                let caller = signed_in(caller).map_err(HttpError)?;
                let ws = workspace_of(&ws).map_err(HttpError)?;
                usage
                    .dataset_usage(&caller, ws, &name, &query)
                    .await
                    .map(|usage| ApiJson(usage).into_response())
                    .map_err(HttpError)
            },
        )
}

/// Runs `work` to its end even when the client goes away: a deploy cut off between two of its steps would wait for the
/// sweep.
async fn to_the_end<F>(work: F) -> Result<Response, HttpError>
where
    F: Future<Output = Result<Response, ApiError>> + Send + 'static,
{
    match tokio::spawn(work).await {
        Ok(answer) => answer.map_err(HttpError),
        // A panic's message can hold a value: only its kind is kept.
        Err(e) => Err(HttpError(internal(Cause::new(if e.is_panic() {
            "the task of the request panicked"
        } else {
            "the task of the request was stopped"
        })))),
    }
}

#[cfg(test)]
mod tests {
    #![expect(
        clippy::unwrap_used,
        clippy::panic,
        reason = "tests: a failed unwrap is the test failing, and one task has to panic"
    )]

    use std::future::{pending, poll_fn};
    use std::task::Poll;

    use krishiv_platform_api::RouteTable;
    use tokio::sync::oneshot;

    use super::*;

    fn runtime() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap()
    }

    /// The status and the logged cause of an internal error.
    fn refusal(answer: Result<Response, HttpError>) -> (u16, String) {
        let HttpError(error) = answer.unwrap_err();
        (error.status(), error.cause().unwrap().to_string())
    }

    #[tokio::test]
    async fn the_work_goes_on_when_the_client_leaves() {
        let (go, wait) = oneshot::channel::<()>();
        let (done, seen) = oneshot::channel::<()>();
        let mut request = Box::pin(to_the_end(async move {
            wait.await.unwrap();
            done.send(()).unwrap();
            Ok(StatusCode::OK.into_response())
        }));
        poll_fn(|cx| {
            assert!(request.as_mut().poll(cx).is_pending());
            Poll::Ready(())
        })
        .await;
        drop(request);
        go.send(()).unwrap();
        seen.await.unwrap();
    }

    #[tokio::test]
    async fn a_panic_is_an_internal_error_without_the_panics_message() {
        let answer = to_the_end(async { panic!("the value 4711") }).await;
        let (status, cause) = refusal(answer);
        assert_eq!(status, 500);
        assert!(
            cause.ends_with("the task of the request panicked"),
            "{cause}"
        );
        assert!(!cause.contains("4711"), "{cause}");
    }

    #[test]
    fn work_stopped_with_its_runtime_is_an_internal_error() {
        let mut request = Box::pin(to_the_end(pending()));
        let first = runtime();
        first.block_on(poll_fn(|cx| {
            assert!(request.as_mut().poll(cx).is_pending());
            Poll::Ready(())
        }));
        drop(first);
        let (status, cause) = refusal(runtime().block_on(request));
        assert_eq!(status, 500);
        assert!(
            cause.ends_with("the task of the request was stopped"),
            "{cause}"
        );
    }

    #[test]
    fn the_routes_make_a_valid_table() {
        assert_eq!(RouteTable::new(super::entries()).err(), None);
    }
}
