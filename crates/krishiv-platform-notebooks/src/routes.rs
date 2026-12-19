// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The routes of notebook sessions, kernels, tickets and presence.

use axum::Extension;
use axum::body::Bytes;
use axum::extract::Path;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use krishiv_platform_api::audited::Recorder;
use krishiv_platform_api::openapi::{Answer, Doc, schema};
use krishiv_platform_api::operation_routes::no_fields;
use krishiv_platform_api::{
    ApiJson, ApiRouter, Audit, Caller, CallerToken, Credential, HttpError, Method, MountError,
    RouteEntry,
};
use krishiv_platform_types::{KernelId, NotebookSessionId, PlatformId};

use crate::common::{
    Notebooks, file_field, file_of, kernel_of, session_of, signed_in, workspace_of,
};
use crate::shapes::{
    CreateNotebookSession, Kernel, KernelList, NotebookHandover, NotebookPresence, NotebookSession,
    NotebookTicket, NotebookTicketRequest, SwitchNotebookCompute,
};
use crate::tickets::TicketAnswer;

/// The route's own ask; the file, the compute and whose row it is are checked in the handler.
const MEMBER: Credential = Credential::Needs {
    verb: "use",
    resource_kind: "workspace",
};

/// `POST /api/v1/w/{ws}/notebook-sessions`.
pub static CREATE_SESSION: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/w/{ws}/notebook-sessions",
    MEMBER,
    Audit::Action("notebook_session.create"),
)
.phase(2)
.doc(Doc {
    operation_id: "create_notebook_session",
    summary: "The caller's session for one notebook: the workspace, the file, the person and the compute its kernels \
              use. Idempotent per person and file: a second call answers the same session.",
    request: Some(schema::<CreateNotebookSession>),
    answers: &[Answer::json(200, "The session.", schema::<NotebookSession>)],
});

/// `GET /api/v1/w/{ws}/notebook-sessions/{session}`.
pub static GET_SESSION: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/notebook-sessions/{session}",
    MEMBER,
    Audit::ReadNotRecorded,
)
.phase(2)
.doc(Doc {
    operation_id: "get_notebook_session",
    summary: "The session and its kernels. An expired session answers 410 `KRISHIV_NOTEBOOK_SESSION_RESTARTED` for a \
              day, then 404.",
    request: None,
    answers: &[Answer::json(200, "The session.", schema::<NotebookSession>)],
});

/// `PATCH /api/v1/w/{ws}/notebook-sessions/{session}`.
pub static SWITCH_COMPUTE: RouteEntry = RouteEntry::new(
    Method::Patch,
    "/api/v1/w/{ws}/notebook-sessions/{session}",
    MEMBER,
    Audit::Action("notebook_session.switch_compute"),
)
.phase(2)
.doc(Doc {
    operation_id: "switch_notebook_compute",
    summary: "Moves the session to another compute: temporary views and settings are gone.",
    request: Some(schema::<SwitchNotebookCompute>),
    answers: &[Answer::json(
        200,
        "The session on its new compute.",
        schema::<NotebookSession>,
    )],
});

/// `DELETE /api/v1/w/{ws}/notebook-sessions/{session}`.
pub static DELETE_SESSION: RouteEntry = RouteEntry::new(
    Method::Delete,
    "/api/v1/w/{ws}/notebook-sessions/{session}",
    MEMBER,
    Audit::Action("notebook_session.delete"),
)
.phase(2)
.doc(Doc {
    operation_id: "delete_notebook_session",
    summary: "Ends the session and stops its kernels.",
    request: None,
    answers: &[Answer::empty(204, "Ended.")],
});

/// `POST /api/v1/w/{ws}/notebook-sessions/{session}/kernels/{kernel}:stop`.
pub static STOP_KERNEL: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/w/{ws}/notebook-sessions/{session}/kernels/{kernel}:stop",
    MEMBER,
    Audit::Action("kernel.stop"),
)
.phase(2)
.doc(Doc {
    operation_id: "stop_kernel",
    summary: "Stops one kernel of the session now; its outputs and the file stay. Another person's kernel needs \
              `MANAGE` on the workspace.",
    request: None,
    answers: &[Answer::json(
        200,
        "The kernel as it stops.",
        schema::<Kernel>,
    )],
});

/// `POST /api/v1/w/{ws}/notebook-tickets`.
pub static CREATE_TICKET: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/w/{ws}/notebook-tickets",
    MEMBER,
    Audit::ReadNotRecorded,
)
.phase(2)
.doc(Doc {
    operation_id: "create_notebook_ticket",
    summary: "A 60 s ticket for the notebook paths of the data plane (read, save, outputs, kernels), renewed every \
              45 s; rights are checked again at each renewal. `edit` only for the person editing, else 409 \
              `KRISHIV_NOTEBOOK_BEING_EDITED` with `details.holder {id, name}` (during a take over, the taker); with \
              `take_over`, 202 `handing_over` until their last save lands. A `read` token gets no ticket, not even a \
              `read` one.",
    request: Some(schema::<NotebookTicketRequest>),
    answers: &[
        Answer::json(200, "The ticket.", schema::<NotebookTicket>),
        Answer::json(
            202,
            "Handing over: ask again after `retry_after_ms`.",
            schema::<NotebookHandover>,
        ),
    ],
});

/// `GET /api/v1/w/{ws}/notebook-presence/{file}`.
pub static GET_PRESENCE: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/notebook-presence/{file}",
    MEMBER,
    Audit::ReadNotRecorded,
)
.phase(2)
.doc(Doc {
    operation_id: "get_notebook_presence",
    summary: "Who is editing the notebook and since when; no content. 404 without read access to the file.",
    request: None,
    answers: &[Answer::json(
        200,
        "The presence.",
        schema::<NotebookPresence>,
    )],
});

/// `DELETE /api/v1/w/{ws}/notebook-presence/{file}`.
pub static RELEASE_PRESENCE: RouteEntry = RouteEntry::new(
    Method::Delete,
    "/api/v1/w/{ws}/notebook-presence/{file}",
    MEMBER,
    Audit::ReadNotRecorded,
)
.phase(2)
.doc(Doc {
    operation_id: "release_notebook_presence",
    summary: "Gives up the caller's own editing row.",
    request: None,
    answers: &[Answer::empty(204, "Given up.")],
});

/// `GET /api/v1/w/{ws}/kernels`.
pub static LIST_KERNELS: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/kernels",
    MEMBER,
    Audit::ReadNotRecorded,
)
.phase(2)
.doc(Doc {
    operation_id: "list_kernels",
    summary: "The caller's live kernels, newest first; with `MANAGE` on the workspace, everyone's. The notebook is \
              named only where the caller may read it.",
    request: None,
    answers: &[Answer::json(200, "The kernels.", schema::<KernelList>)],
});

/// Every route of this module.
#[must_use]
pub fn entries() -> Vec<&'static RouteEntry> {
    vec![
        &CREATE_SESSION,
        &GET_SESSION,
        &SWITCH_COMPUTE,
        &DELETE_SESSION,
        &STOP_KERNEL,
        &CREATE_TICKET,
        &GET_PRESENCE,
        &RELEASE_PRESENCE,
        &LIST_KERNELS,
    ]
}

const SESSION: &str = NotebookSessionId::KIND.name;

/// Mounts the routes on `router`.
///
/// # Errors
/// [`MountError`] when an entry is not in the router's table or is mounted twice.
pub fn mount_notebooks<S>(
    router: ApiRouter<S>,
    notebooks: &Notebooks,
) -> Result<ApiRouter<S>, MountError>
where
    S: Clone + Send + Sync + 'static,
{
    let router = mount_sessions(router, notebooks)?;
    let n = notebooks.clone();
    let router = router.mount(
        &CREATE_TICKET,
        move |caller: Option<Extension<Caller>>,
              token: Option<Extension<CallerToken>>,
              Path(ws): Path<String>,
              ApiJson(body): ApiJson<NotebookTicketRequest>| async move {
            let caller = signed_in(caller)?;
            let ws = workspace_of(&ws).map_err(HttpError)?;
            let answer = n
                .ticket(&caller, ws, &body, token.is_some())
                .await
                .map_err(HttpError)?;
            Ok::<Response, HttpError>(match answer {
                TicketAnswer::Ticket(ticket) => ApiJson(ticket).into_response(),
                TicketAnswer::Handover(handover) => {
                    (StatusCode::ACCEPTED, ApiJson(handover)).into_response()
                }
            })
        },
    )?;
    let n = notebooks.clone();
    let router = router.mount(
        &GET_PRESENCE,
        move |caller: Option<Extension<Caller>>, Path((ws, file)): Path<(String, String)>| async move {
            let caller = signed_in(caller)?;
            let ws = workspace_of(&ws).map_err(HttpError)?;
            let file = file_of(&file).map_err(HttpError)?;
            n.read_presence(&caller, ws, file)
                .await
                .map(ApiJson)
                .map_err(HttpError)
        },
    )?;
    let n = notebooks.clone();
    let router = router.mount(
        &RELEASE_PRESENCE,
        move |caller: Option<Extension<Caller>>,
              Path((ws, file)): Path<(String, String)>,
              body: Bytes| async move {
            let caller = signed_in(caller)?;
            no_fields(&body).map_err(HttpError)?;
            let ws = workspace_of(&ws).map_err(HttpError)?;
            let file = file_of(&file).map_err(HttpError)?;
            n.release_presence(&caller, ws, file)
                .await
                .map(|()| StatusCode::NO_CONTENT)
                .map_err(HttpError)
        },
    )?;
    let n = notebooks.clone();
    router.mount(
        &LIST_KERNELS,
        move |caller: Option<Extension<Caller>>, Path(ws): Path<String>| async move {
            let caller = signed_in(caller)?;
            let ws = workspace_of(&ws).map_err(HttpError)?;
            n.list_kernels(&caller, ws)
                .await
                .map(ApiJson)
                .map_err(HttpError)
        },
    )
}

fn mount_sessions<S>(
    router: ApiRouter<S>,
    notebooks: &Notebooks,
) -> Result<ApiRouter<S>, MountError>
where
    S: Clone + Send + Sync + 'static,
{
    let n = notebooks.clone();
    let router = router.mount(
        &CREATE_SESSION,
        move |caller: Option<Extension<Caller>>,
              recorder: Recorder,
              Path(ws): Path<String>,
              ApiJson(body): ApiJson<CreateNotebookSession>| async move {
            let caller = signed_in(caller)?;
            let ws = workspace_of(&ws).map_err(HttpError)?;
            let made = match file_field(&body.file_id) {
                Ok(file) => {
                    n.create_session(&caller, ws, file, body.compute.as_deref(), &recorder)
                        .await
                }
                Err(error) => Err(error),
            };
            match made {
                Ok(session) => Ok(ApiJson(session)),
                Err(error) => Err(n
                    .failed(
                        (&caller, ws),
                        &recorder,
                        &CREATE_SESSION,
                        (SESSION, None),
                        error,
                    )
                    .await),
            }
        },
    )?;
    let n = notebooks.clone();
    let router =
        router.mount(
            &GET_SESSION,
            move |caller: Option<Extension<Caller>>,
                  Path((ws, session)): Path<(String, String)>| async move {
                let caller = signed_in(caller)?;
                let ws = workspace_of(&ws).map_err(HttpError)?;
                let session = session_of(&session).map_err(HttpError)?;
                n.read_session(&caller, ws, session)
                    .await
                    .map(ApiJson)
                    .map_err(HttpError)
            },
        )?;
    let n = notebooks.clone();
    let router = router.mount(
        &SWITCH_COMPUTE,
        move |caller: Option<Extension<Caller>>,
              recorder: Recorder,
              Path((ws, session)): Path<(String, String)>,
              ApiJson(body): ApiJson<SwitchNotebookCompute>| async move {
            let caller = signed_in(caller)?;
            let ws = workspace_of(&ws).map_err(HttpError)?;
            let session = session_of(&session).map_err(HttpError)?;
            match n
                .switch_compute(&caller, ws, session, &body.compute, &recorder)
                .await
            {
                Ok(session) => Ok(ApiJson(session)),
                Err(error) => {
                    let id = NotebookSessionId::from_uuid(session).to_string();
                    Err(n
                        .failed(
                            (&caller, ws),
                            &recorder,
                            &SWITCH_COMPUTE,
                            (SESSION, Some(&id)),
                            error,
                        )
                        .await)
                }
            }
        },
    )?;
    let n = notebooks.clone();
    let router = router.mount(
        &DELETE_SESSION,
        move |caller: Option<Extension<Caller>>,
              recorder: Recorder,
              Path((ws, session)): Path<(String, String)>,
              body: Bytes| async move {
            let caller = signed_in(caller)?;
            no_fields(&body).map_err(HttpError)?;
            let ws = workspace_of(&ws).map_err(HttpError)?;
            let session = session_of(&session).map_err(HttpError)?;
            match n.end_session(&caller, ws, session, &recorder).await {
                Ok(()) => Ok(StatusCode::NO_CONTENT),
                Err(error) => {
                    let id = NotebookSessionId::from_uuid(session).to_string();
                    Err(n
                        .failed(
                            (&caller, ws),
                            &recorder,
                            &DELETE_SESSION,
                            (SESSION, Some(&id)),
                            error,
                        )
                        .await)
                }
            }
        },
    )?;
    let n = notebooks.clone();
    router.mount(
        &STOP_KERNEL,
        move |caller: Option<Extension<Caller>>,
              recorder: Recorder,
              Path((ws, session, kernel)): Path<(String, String, String)>,
              body: Bytes| async move {
            let caller = signed_in(caller)?;
            no_fields(&body).map_err(HttpError)?;
            let ws = workspace_of(&ws).map_err(HttpError)?;
            let session = session_of(&session).map_err(HttpError)?;
            let kernel = kernel_of(&kernel).map_err(HttpError)?;
            match n.stop_kernel(&caller, ws, session, kernel, &recorder).await {
                Ok(stopped) => Ok(ApiJson(stopped)),
                Err(error) => {
                    let id = KernelId::from_uuid(kernel).to_string();
                    Err(n
                        .failed(
                            (&caller, ws),
                            &recorder,
                            &STOP_KERNEL,
                            (KernelId::KIND.name, Some(&id)),
                            error,
                        )
                        .await)
                }
            }
        },
    )
}
