// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What the data plane's notebook relay asks of `platformd`, on the program-internal listeners.

use axum::http::header::CONTENT_TYPE;
use axum::response::IntoResponse as _;
use krishiv_platform_api::audited::Recorder;
use krishiv_platform_api::internal::{CallerKind, Object, Program};
use krishiv_platform_api::openapi::{Answer, Doc, schema};
use krishiv_platform_api::{
    ApiJson, ApiRouter, Audit, Caller, HttpError, Listener, Method, MountError, RouteEntry,
    store_error,
};
use krishiv_platform_types::{ApiError, ErrorCode, PlatformId, VolumeId, WorkspaceId};

use crate::Notebooks;
use crate::common::file_field;
use crate::shapes::{
    AuthorizeNotebookFile, NotebookFileRead, NotebookFileVerb, NotebookTicketKeys,
};

/// The relay: the data plane's `relay` role over the TLS listener, and, when it runs beside `platformd` as
/// `platformd`'s own user, over the Unix socket, whose peers carry `platformd`'s `platform-mcp` role. No other role of
/// the data plane is admitted.
///
/// The answer is the platform's whole public key set, which also verifies other tokens: the relay accepts a ticket
/// only with the issuer `platform` and the audience `krishiv-notebook-relay`.
const CALLERS: &[CallerKind] = &[
    CallerKind::Program {
        program: Program::Dataplane,
        role: Some("relay"),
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

/// `POST /internal/v1/notebook-files:authorize`.
pub static FILE_AUTHORIZE: RouteEntry = RouteEntry::internal(
    Method::Post,
    "/internal/v1/notebook-files:authorize",
    Listener::ProgramInternal,
    CALLERS,
    Object::CheckedByHandler("the notebook of the ticket, for the ticket's person"),
    Audit::AuditedRead("file.download"),
)
.phase(2)
.doc(Doc {
    operation_id: "authorize_notebook_file",
    summary: "A short-lived URL of one notebook's bytes, for the person whose ticket the relay holds.",
    request: Some(schema::<AuthorizeNotebookFile>),
    answers: &[Answer::json(
        200,
        "Where to read the notebook, for 5 minutes.",
        schema::<NotebookFileRead>,
    )],
});

/// How long a URL of a notebook's bytes reads.
const URL_SECONDS: u32 = 5 * 60;

impl Notebooks {
    /// The person's rights are read again here: a ticket says who asks, and a right lost since it was cut is lost.
    async fn authorize_read(
        &self,
        request: &AuthorizeNotebookFile,
        recorder: Recorder,
    ) -> Result<NotebookFileRead, ApiError> {
        // Reading is the only verb; another one stops compiling here until it has its own check.
        let NotebookFileVerb::Read = request.verb;
        let file = file_field(&request.file_id)?;
        let presented = self.mint.verify(&request.ticket, self.clock.now())?;
        if presented.file != file {
            return Err(ApiError::new(
                ErrorCode::PermissionDenied,
                "This ticket is for another notebook.",
            ));
        }
        let caller = Caller {
            org_id: presented.org,
            principal_id: presented.person,
        };
        let workspace = presented.workspace;
        let params = [(
            "ws".to_owned(),
            WorkspaceId::from_uuid(workspace).to_string(),
        )];
        if !self
            .holds
            .holds(&caller, "use", "workspace", &params)
            .await?
        {
            return Err(ApiError::not_found());
        }
        let mut tx = self.tx(&caller, workspace).await?;
        let facts = self.file(&mut tx, &caller, workspace, file).await?;
        tx.commit().await.map_err(store_error)?;
        let read = self
            .contents
            .read_url(
                &caller,
                workspace,
                &facts,
                URL_SECONDS,
                &recorder.by(caller),
            )
            .await?;
        let volume = volume_name(&facts.path, &read.path).ok_or_else(|| {
            ApiError::new(
                ErrorCode::Internal,
                "This did not finish. Try again. If it keeps happening, send the support id to your admin.",
            )
        })?;
        Ok(NotebookFileRead {
            url: read.url,
            volume,
            volume_id: VolumeId::from_uuid(facts.volume).to_string(),
            path: read.path,
            size: read.size,
            version: read.version,
            modified_at: read.modified_at,
            modified_by: read.modified_by,
        })
    }
}

/// The volume's full name, of `/Volumes/<catalog>/<schema>/<volume>/<path>` and that path. A name may hold `/`, so
/// the path is taken off the end.
fn volume_name(full: &str, path: &str) -> Option<String> {
    let volume = full
        .strip_prefix("/Volumes/")?
        .strip_suffix(path)?
        .strip_suffix('/')?;
    Some(volume.splitn(3, '/').collect::<Vec<_>>().join("."))
}

/// The entries [`mount`] mounts.
#[must_use]
pub fn entries() -> Vec<&'static RouteEntry> {
    vec![&TICKET_KEYS, &FILE_AUTHORIZE]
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
    let router = router.mount(&TICKET_KEYS, move || async move {
        n.mint
            .key_set()
            .map(|keys| ([(CONTENT_TYPE, "application/json")], keys).into_response())
            .map_err(HttpError)
    })?;
    let n = notebooks.clone();
    router.mount(
        &FILE_AUTHORIZE,
        move |recorder: Recorder, ApiJson(body): ApiJson<AuthorizeNotebookFile>| async move {
            n.authorize_read(&body, recorder)
                .await
                .map(ApiJson)
                .map_err(HttpError)
        },
    )
}
