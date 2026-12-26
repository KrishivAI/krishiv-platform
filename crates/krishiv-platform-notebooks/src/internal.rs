// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What the data plane's notebook relay asks of `platformd`, on the program-internal listeners.

use axum::http::header::CONTENT_TYPE;
use axum::response::IntoResponse as _;
use krishiv_platform_api::internal::{CallerKind, Object, Program};
use krishiv_platform_api::openapi::{Answer, Doc, schema};
use krishiv_platform_api::{ApiRouter, Audit, HttpError, Listener, Method, MountError, RouteEntry};

use crate::Notebooks;
use crate::shapes::NotebookTicketKeys;

/// The relay: the data plane over the TLS listener, and, when it runs beside `platformd` as `platformd`'s own user,
/// over the Unix socket, whose peers carry `platformd`'s `platform-mcp` role.
const CALLERS: &[CallerKind] = &[
    CallerKind::Program {
        program: Program::Dataplane,
        role: None,
    },
    CallerKind::Program {
        program: Program::Platformd,
        role: Some("platform-mcp"),
    },
];

/// `GET /internal/v1/notebook-ticket-keys`.
pub static TICKET_KEYS: RouteEntry = RouteEntry::internal(
    Method::Get,
    "/internal/v1/notebook-ticket-keys",
    Listener::ProgramInternal,
    CALLERS,
    Object::CheckedByHandler("public keys, the same for every organization"),
    Audit::ReadNotRecorded,
)
.phase(2)
.doc(Doc {
    operation_id: "notebook_ticket_keys",
    summary: "The public keys notebook tickets are signed with, as a JSON Web Key Set.",
    request: None,
    answers: &[Answer::json(
        200,
        "The key that signs, and the next and previous ones if there are any.",
        schema::<NotebookTicketKeys>,
    )],
});

/// The entries [`mount`] mounts.
#[must_use]
pub fn entries() -> Vec<&'static RouteEntry> {
    vec![&TICKET_KEYS]
}

/// Mounts [`entries`].
///
/// # Errors
/// [`MountError`] as [`ApiRouter::mount`].
pub fn mount<S>(router: ApiRouter<S>, notebooks: &Notebooks) -> Result<ApiRouter<S>, MountError>
where
    S: Clone + Send + Sync + 'static,
{
    let n = notebooks.clone();
    router.mount(&TICKET_KEYS, move || async move {
        n.mint
            .key_set()
            .map(|keys| ([(CONTENT_TYPE, "application/json")], keys).into_response())
            .map_err(HttpError)
    })
}
