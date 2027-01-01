// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The routes of streams and of requests to sync one again. As with the other routes of pipelines, the table asks only
//! for the use of the workspace and the handler checks the verb on the pipeline.

use axum::Extension;
use axum::body::Bytes;
use axum::extract::{Path, RawQuery};
use axum::response::IntoResponse as _;
use krishiv_platform_api::audited::Recorder;
use krishiv_platform_api::idempotency::IdempotentRequest;
use krishiv_platform_api::openapi::{Answer, Doc, QueryParam, page_of, schema};
use krishiv_platform_api::{
    ApiJson, ApiQuery, ApiRouter, Audit, Caller, HttpError, Method, MountError, RouteEntry,
};

use crate::checks::{object_body, signed_in, workspace_of};
use crate::pipelines::{PageQuery, Pipelines};
use crate::record::By;
use crate::resync::{ConfirmResync, DetachStream, ResyncRequest, ResyncStream};
use crate::routes::WORKSPACE_USE;
use crate::stream_pages::{IngestEvent, IngestStream, StreamsQuery};

pub(crate) static STREAMS: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/ingest/streams",
    WORKSPACE_USE,
    Audit::ReadNotRecorded,
)
.phase(2)
.lists(&["created_at, newest first", "id"])
.query(&[
    QueryParam::optional("pipeline_id", "Only the streams of this pipeline."),
    QueryParam::optional(
        "state",
        "Only streams in this state. Without it, removed streams are left out.",
    ),
])
.doc(Doc {
    operation_id: "list_ingest_streams",
    summary: "List the tables whose changes pipelines read from databases",
    request: None,
    answers: &[Answer::json(
        200,
        "A page of streams. It can be shorter than asked while there are more.",
        page_of::<IngestStream>,
    )],
});

pub(crate) static STREAM: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/ingest/streams/{stream}",
    WORKSPACE_USE,
    Audit::ReadNotRecorded,
)
.phase(2)
.doc(Doc {
    operation_id: "get_ingest_stream",
    summary: "Get how one table stands that a pipeline reads the changes of",
    request: None,
    answers: &[Answer::json(200, "The stream.", schema::<IngestStream>)],
});

pub(crate) static STREAM_EVENTS: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/ingest/streams/{stream}/events",
    WORKSPACE_USE,
    Audit::ReadNotRecorded,
)
.phase(2)
.lists(&["seq, newest first", "id"])
.doc(Doc {
    operation_id: "list_ingest_stream_events",
    summary: "List what happened to a stream",
    request: None,
    answers: &[Answer::json(
        200,
        "A page of events.",
        page_of::<IngestEvent>,
    )],
});

pub(crate) static DETACH: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/w/{ws}/ingest/streams/{stream}:detach",
    WORKSPACE_USE,
    Audit::Action("ingest_stream.detach"),
)
.phase(2)
.doc(Doc {
    operation_id: "detach_ingest_stream",
    summary: "Stop reading the changes of one table, while the others of the pipeline go on",
    request: Some(schema::<DetachStream>),
    answers: &[Answer::json(
        202,
        "The stream, now `removed`. The next run takes it out of the replication slot. The target table stays.",
        schema::<IngestStream>,
    )],
});

pub(crate) static RESYNC: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/w/{ws}/ingest/streams/{stream}:resync",
    WORKSPACE_USE,
    Audit::Action("ingest_stream.resync"),
)
.phase(2)
.doc(Doc {
    operation_id: "resync_ingest_stream",
    summary: "Ask what it costs to sync one table again from the start",
    request: Some(schema::<ResyncStream>),
    answers: &[Answer::json(
        201,
        "The request with its estimate. Nothing happens until it is confirmed.",
        schema::<ResyncRequest>,
    )],
});

pub(crate) static RESYNC_REQUEST: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/resync-requests/{resync}",
    WORKSPACE_USE,
    Audit::ReadNotRecorded,
)
.phase(2)
.doc(Doc {
    operation_id: "get_resync_request",
    summary: "Get a request to sync a table again",
    request: None,
    answers: &[Answer::json(200, "The request.", schema::<ResyncRequest>)],
});

pub(crate) static CONFIRM_RESYNC: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/w/{ws}/resync-requests/{resync}:confirm",
    WORKSPACE_USE,
    Audit::Action("resync_request.confirm"),
)
.phase(2)
.doc(Doc {
    operation_id: "confirm_resync_request",
    summary: "Empty the target table and fill it again from the source, in the next run",
    request: Some(schema::<ConfirmResync>),
    answers: &[Answer::json(
        202,
        "The request, now `confirmed`.",
        schema::<ResyncRequest>,
    )],
});

pub(crate) fn entries() -> [&'static RouteEntry; 7] {
    [
        &STREAMS,
        &STREAM,
        &STREAM_EVENTS,
        &DETACH,
        &RESYNC,
        &RESYNC_REQUEST,
        &CONFIRM_RESYNC,
    ]
}

/// Mounts the routes of streams.
pub(crate) fn mount_streams<S>(
    router: ApiRouter<S>,
    pipelines: &Pipelines,
) -> Result<ApiRouter<S>, MountError>
where
    S: Clone + Send + Sync + 'static,
{
    let (list, get, events) = (pipelines.clone(), pipelines.clone(), pipelines.clone());
    let router =
        router
            .mount(
                &STREAMS,
                move |caller: Option<Extension<Caller>>,
                      Path(ws): Path<String>,
                      RawQuery(raw): RawQuery,
                      ApiQuery(query): ApiQuery<StreamsQuery>| async move {
                    let caller = signed_in(caller).map_err(HttpError)?;
                    let ws = workspace_of(&ws).map_err(HttpError)?;
                    list.streams(&caller, ws, &query, raw.as_deref())
                        .await
                        .map(|page| ApiJson(page).into_response())
                        .map_err(HttpError)
                },
            )?
            .mount(
                &STREAM,
                move |caller: Option<Extension<Caller>>,
                      Path((ws, stream)): Path<(String, String)>| async move {
                    let caller = signed_in(caller).map_err(HttpError)?;
                    let ws = workspace_of(&ws).map_err(HttpError)?;
                    get.stream(&caller, ws, &stream)
                        .await
                        .map(|stream| ApiJson(stream).into_response())
                        .map_err(HttpError)
                },
            )?
            .mount(
                &STREAM_EVENTS,
                move |caller: Option<Extension<Caller>>,
                      Path((ws, stream)): Path<(String, String)>,
                      RawQuery(raw): RawQuery,
                      ApiQuery(query): ApiQuery<PageQuery>| async move {
                    let caller = signed_in(caller).map_err(HttpError)?;
                    let ws = workspace_of(&ws).map_err(HttpError)?;
                    events
                        .stream_events(&caller, ws, &stream, &query, raw.as_deref())
                        .await
                        .map(|page| ApiJson(page).into_response())
                        .map_err(HttpError)
                },
            )?;
    mount_writes(router, pipelines)
}

fn mount_writes<S>(router: ApiRouter<S>, pipelines: &Pipelines) -> Result<ApiRouter<S>, MountError>
where
    S: Clone + Send + Sync + 'static,
{
    let (detach, resync) = (pipelines.clone(), pipelines.clone());
    let (request, confirm) = (pipelines.clone(), pipelines.clone());
    router
        .mount(
            &DETACH,
            move |caller: Option<Extension<Caller>>,
                  recorder: Recorder,
                  Path((ws, stream)): Path<(String, String)>,
                  IdempotentRequest(reservation): IdempotentRequest,
                  body: Bytes| async move {
                let by = By::of(caller, recorder).map_err(HttpError)?;
                let ws = workspace_of(&ws).map_err(HttpError)?;
                let sent: DetachStream =
                    object_body(&body, "the detaching of a stream").map_err(HttpError)?;
                detach
                    .detach(by, ws, &stream, sent, reservation)
                    .await
                    .map_err(HttpError)
            },
        )?
        .mount(
            &RESYNC,
            move |caller: Option<Extension<Caller>>,
                  recorder: Recorder,
                  Path((ws, stream)): Path<(String, String)>,
                  IdempotentRequest(reservation): IdempotentRequest,
                  body: Bytes| async move {
                let by = By::of(caller, recorder).map_err(HttpError)?;
                let ws = workspace_of(&ws).map_err(HttpError)?;
                let sent: ResyncStream =
                    object_body(&body, "a request to sync a stream").map_err(HttpError)?;
                resync
                    .ask_resync(by, ws, &stream, sent, reservation)
                    .await
                    .map_err(HttpError)
            },
        )?
        .mount(
            &RESYNC_REQUEST,
            move |caller: Option<Extension<Caller>>,
                  Path((ws, resync)): Path<(String, String)>| async move {
                let caller = signed_in(caller).map_err(HttpError)?;
                let ws = workspace_of(&ws).map_err(HttpError)?;
                request
                    .resync_request(&caller, ws, &resync)
                    .await
                    .map(|request| ApiJson(request).into_response())
                    .map_err(HttpError)
            },
        )?
        .mount(
            &CONFIRM_RESYNC,
            move |caller: Option<Extension<Caller>>,
                  recorder: Recorder,
                  Path((ws, resync)): Path<(String, String)>,
                  IdempotentRequest(reservation): IdempotentRequest,
                  body: Bytes| async move {
                let by = By::of(caller, recorder).map_err(HttpError)?;
                let ws = workspace_of(&ws).map_err(HttpError)?;
                let sent: ConfirmResync =
                    object_body(&body, "the confirmation of a sync").map_err(HttpError)?;
                confirm
                    .confirm_resync(by, ws, &resync, sent, reservation)
                    .await
                    .map_err(HttpError)
            },
        )
}
