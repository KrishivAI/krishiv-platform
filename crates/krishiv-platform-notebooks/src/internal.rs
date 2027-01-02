// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What the data plane's notebook relay asks of `platformd`, on the program-internal listeners.

use axum::http::header::CONTENT_TYPE;
use axum::response::IntoResponse as _;
use krishiv_platform_api::audited::{Attempt, Changed, Recorder};
use krishiv_platform_api::internal::{CallerKind, Object, Program};
use krishiv_platform_api::openapi::{Answer, Doc, schema};
use krishiv_platform_api::{
    ApiJson, ApiRouter, Audit, Caller, HttpError, Listener, Method, MountError, RouteEntry,
    store_error,
};
use krishiv_platform_ext::storage::checksum::full_sha256_digest;
use krishiv_platform_store::records::audit::{Object as Audited, RecordTable};
use krishiv_platform_types::{
    ApiError, ErrorCode, FileId, KernelId, PlatformId, VolumeId, WorkspaceId,
};
use uuid::Uuid;

use crate::Notebooks;
use crate::common::{MAX_SAVE_BYTES, file_field, session_of};
use crate::seams::{FileFacts, Presented, Save, Upload};
use crate::shapes::{
    AuthorizeNotebookFile, CommitNotebookFile, Kernel, NotebookFileAnswer, NotebookFileCommitted,
    NotebookFileRead, NotebookFileVerb, NotebookFileWrite, NotebookTicketKeys, StartNotebookKernel,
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
    summary: "A short-lived URL to read one notebook's bytes, or to upload a save of it, for the person whose ticket \
              the relay holds.",
    request: Some(schema::<AuthorizeNotebookFile>),
    answers: &[Answer::json(
        200,
        "Where to read the notebook (`read`), or where to upload it (`write`).",
        schema::<NotebookFileAnswer>,
    )],
});

/// `POST /internal/v1/notebook-files:commit`.
pub static FILE_COMMIT: RouteEntry = RouteEntry::internal(
    Method::Post,
    "/internal/v1/notebook-files:commit",
    Listener::ProgramInternal,
    CALLERS,
    Object::CheckedByHandler("the notebook of the ticket, for the ticket's person"),
    Audit::Action("file.commit"),
)
.phase(2)
.doc(Doc {
    operation_id: "commit_notebook_file",
    summary: "Makes an uploaded save the notebook's current version.",
    request: Some(schema::<CommitNotebookFile>),
    answers: &[Answer::json(
        200,
        "The new version.",
        schema::<NotebookFileCommitted>,
    )],
});

/// A kernel is started for a browser's channels only, which the relay holds: no other program starts one.
const KERNEL_CALLERS: &[CallerKind] = &[CallerKind::Program {
    program: Program::Dataplane,
    role: Some("relay"),
}];

/// `POST /internal/v1/kernels:start`.
pub static KERNEL_START: RouteEntry = RouteEntry::internal(
    Method::Post,
    "/internal/v1/kernels:start",
    Listener::ProgramInternal,
    KERNEL_CALLERS,
    Object::CheckedByHandler("the notebook session of the ticket's person"),
    Audit::Action("kernel.start"),
)
.phase(2)
.doc(Doc {
    operation_id: "start_notebook_kernel",
    summary: "Starts the Python kernel of a notebook session for the person whose ticket to run the relay holds, or \
              answers the one that is live.",
    request: Some(schema::<StartNotebookKernel>),
    answers: &[Answer::json(200, "The kernel.", schema::<Kernel>)],
});

/// How long a URL of a notebook's bytes reads, and a save's handle lives.
const URL_SECONDS: u32 = 5 * 60;

/// How long the one handle of a person being taken over lives.
const LAST_SAVE_SECONDS: u32 = 5;

impl Notebooks {
    /// What the ticket proves, for `file`, and the notebook as its person sees it now. The person's rights are read
    /// again here: a ticket says who asks, and a right lost since it was cut is lost.
    async fn presented(
        &self,
        file_id: &str,
        ticket: &str,
    ) -> Result<(Presented, Caller, FileFacts), ApiError> {
        let file = file_field(file_id)?;
        let presented = self.mint.verify(ticket, self.clock.now())?;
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
        Ok((presented, caller, facts))
    }

    async fn authorize(
        &self,
        request: &AuthorizeNotebookFile,
        recorder: Recorder,
    ) -> Result<NotebookFileAnswer, ApiError> {
        let (presented, caller, facts) = self.presented(&request.file_id, &request.ticket).await?;
        match request.verb {
            NotebookFileVerb::Read => self
                .authorize_read(caller, presented.workspace, &facts, Some(recorder))
                .await
                .map(NotebookFileAnswer::Read),
            NotebookFileVerb::Check => self
                .authorize_read(caller, presented.workspace, &facts, None)
                .await
                .map(NotebookFileAnswer::Read),
            NotebookFileVerb::Write => self
                .authorize_write(request, presented, caller, &facts)
                .await
                .map(NotebookFileAnswer::Write),
        }
    }

    async fn authorize_read(
        &self,
        caller: Caller,
        workspace: Uuid,
        facts: &FileFacts,
        recorder: Option<Recorder>,
    ) -> Result<NotebookFileRead, ApiError> {
        // With no recorder this is `check`: no URL, and no download recorded.
        let read = match recorder {
            Some(recorder) => {
                self.contents
                    .read_url(&caller, workspace, facts, URL_SECONDS, &recorder.by(caller))
                    .await?
            }
            None => self.contents.current(&caller, workspace, facts).await?,
        };
        Ok(NotebookFileRead {
            url: read.url,
            etag: read.etag,
            volume: facts.volume_name.clone(),
            volume_id: VolumeId::from_uuid(facts.volume).to_string(),
            path: read.path,
            size: read.size,
            version: read.version,
            modified_at: read.modified_at,
            modified_by: read.modified_by,
        })
    }

    /// The handle is cut while the editing row is held, so a take over either comes first and this save is refused,
    /// or comes after and voids the handle.
    async fn authorize_write(
        &self,
        request: &AuthorizeNotebookFile,
        presented: Presented,
        caller: Caller,
        facts: &FileFacts,
    ) -> Result<NotebookFileWrite, ApiError> {
        let generation = may_save(&presented, facts)?;
        // A token that is not one of ours names no version of this file: the notebook is not at it.
        let base = request
            .base_version
            .as_deref()
            .ok_or_else(|| missing("base_version"))?
            .parse::<Uuid>()
            .map_err(|_| changed())?;
        let size = request
            .size
            .filter(|size| (1..=MAX_SAVE_BYTES).contains(size))
            .ok_or_else(|| missing("size"))?;
        let checksum = request
            .checksum_sha256
            .as_deref()
            .filter(|checksum| full_sha256_digest(checksum).is_some())
            .ok_or_else(|| missing("checksum_sha256"))?;
        let workspace = presented.workspace;
        let now = self.clock.now();
        let mut tx = self.tx(&caller, workspace).await?;
        let mut held = self
            .hold_presence(&mut tx, &caller, workspace, facts.id, now)
            .await?;
        let holds = held.now.generation == generation
            && held.now.holder.is_some_and(|h| h.id == caller.principal_id)
            && held.now.over.is_none_or(|over| over.save.is_none());
        if !holds {
            return Err(not_editing());
        }
        let seconds = if held.now.over.is_some() {
            LAST_SAVE_SECONDS
        } else {
            URL_SECONDS
        };
        let handle = self
            .contents
            .cut_save(
                &mut tx,
                &caller,
                Save {
                    file: facts,
                    base,
                    generation,
                    seconds,
                },
            )
            .await?;
        if let Some(over) = &mut held.now.over {
            over.save = Some(handle.id);
        }
        self.keep_presence(&mut tx, &held).await?;
        tx.commit().await.map_err(store_error)?;
        let upload = Upload {
            size,
            checksum_sha256: checksum,
            seconds,
        };
        let signed = self
            .contents
            .upload_url(&caller, workspace, facts, &handle, upload)
            .await;
        let url = match signed {
            Ok(url) => url,
            Err(error) => {
                // No URL went out, so this handle saves nothing: the last save of a take over is still to be had.
                // Best effort: the answer is why there is no URL.
                let _ = self
                    .give_back(&caller, workspace, facts.id, handle.id)
                    .await;
                return Err(error);
            }
        };
        Ok(NotebookFileWrite {
            url: url.url,
            headers: url.headers,
            handle_id: handle.id.to_string(),
        })
    }

    /// The commit checks what the cut checked, but for the editing row: a row that went to somebody else voided
    /// the handle.
    async fn commit_file(
        &self,
        request: &CommitNotebookFile,
        recorder: Recorder,
    ) -> Result<NotebookFileCommitted, ApiError> {
        let (presented, caller, facts) = self.presented(&request.file_id, &request.ticket).await?;
        may_save(&presented, &facts)?;
        let handle = request
            .handle_id
            .parse::<Uuid>()
            .map_err(|_| missing("handle_id"))?;
        let file = FileId::from_uuid(facts.id).to_string();
        let volume = VolumeId::from_uuid(facts.volume).to_string();
        let changed = Changed {
            table: RecordTable::Workspace,
            object: Audited {
                kind: "file",
                id: Some(&file),
                name: None,
            },
            changes: &[],
            details: &[("volume", &volume)],
            compute_id: None,
        };
        let recorder = recorder.by(caller);
        let committed = self
            .contents
            .commit_save(&caller, presented.workspace, &facts, handle)
            .await;
        let (mut tx, version) = match committed {
            Ok(committed) => committed,
            Err(error) => {
                let tx = self.tx(&caller, presented.workspace).await?;
                let attempt = Attempt::begin(tx).await.map_err(|e| e.0)?;
                return Err(attempt
                    .failed(&recorder, &FILE_COMMIT, &changed, HttpError(error))
                    .await
                    .0);
            }
        };
        recorder
            .record(&mut tx, &FILE_COMMIT, &changed)
            .await
            .map_err(|e| e.0)?;
        tx.commit().await.map_err(store_error)?;
        Ok(NotebookFileCommitted {
            version: version.to_string(),
        })
    }
}

impl Notebooks {
    async fn start_for_ticket(
        &self,
        request: &StartNotebookKernel,
        recorder: Recorder,
    ) -> Result<Kernel, HttpError> {
        let presented = self
            .mint
            .verify(&request.ticket, self.clock.now())
            .map_err(HttpError)?;
        if !presented.run {
            return Err(HttpError(ApiError::new(
                ErrorCode::PermissionDenied,
                "Starting a kernel needs a ticket to run.",
            )));
        }
        let caller = Caller {
            org_id: presented.org,
            principal_id: presented.person,
        };
        let session = session_of(&request.session_id).map_err(HttpError)?;
        let recorder = recorder.by(caller);
        let workspace = presented.workspace;
        match self
            .start_kernel(&caller, workspace, session, presented.file, &recorder)
            .await
        {
            Ok(kernel) => Ok(kernel),
            Err(error) => Err(self
                .failed(
                    (&caller, workspace),
                    &recorder,
                    &KERNEL_START,
                    (KernelId::KIND.name, None),
                    error,
                )
                .await),
        }
    }

    /// Frees the take over's last save that `handle` took.
    async fn give_back(
        &self,
        caller: &Caller,
        workspace: Uuid,
        file: Uuid,
        handle: Uuid,
    ) -> Result<(), ApiError> {
        let now = self.clock.now();
        let mut tx = self.tx(caller, workspace).await?;
        let held = self
            .hold_presence_without(&mut tx, caller, workspace, file, Some(handle), now)
            .await?;
        self.keep_presence(&mut tx, &held).await?;
        tx.commit().await.map_err(store_error)
    }
}

/// The generation of an `edit` ticket of a person who may write the file.
fn may_save(presented: &Presented, facts: &FileFacts) -> Result<i64, ApiError> {
    let generation = presented.generation.ok_or_else(|| {
        ApiError::new(
            ErrorCode::PermissionDenied,
            "A save needs a ticket to edit.",
        )
    })?;
    if !facts.may_write {
        return Err(ApiError::new(
            ErrorCode::PermissionDenied,
            "You may read this notebook but not save it.",
        ));
    }
    Ok(generation)
}

fn missing(field: &str) -> ApiError {
    ApiError::new(
        ErrorCode::InvalidRequest,
        format!("`{field}` is missing or not valid."),
    )
}

fn changed() -> ApiError {
    ApiError::new(
        ErrorCode::Conflict,
        "The notebook was changed by another save.",
    )
    .with_class("KRISHIV_NOTEBOOK_CHANGED", None)
}

fn not_editing() -> ApiError {
    ApiError::new(
        ErrorCode::Conflict,
        "Somebody else is editing this notebook, so it was not saved.",
    )
    .with_class("KRISHIV_NOTEBOOK_BEING_EDITED", None)
}

/// The entries [`mount`] mounts.
#[must_use]
pub fn entries() -> Vec<&'static RouteEntry> {
    vec![&TICKET_KEYS, &FILE_AUTHORIZE, &FILE_COMMIT, &KERNEL_START]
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
    let router = router.mount(
        &FILE_AUTHORIZE,
        move |recorder: Recorder, ApiJson(body): ApiJson<AuthorizeNotebookFile>| async move {
            n.authorize(&body, recorder)
                .await
                .map(ApiJson)
                .map_err(HttpError)
        },
    )?;
    let n = notebooks.clone();
    let router = router.mount(
        &KERNEL_START,
        move |recorder: Recorder, ApiJson(body): ApiJson<StartNotebookKernel>| async move {
            n.start_for_ticket(&body, recorder).await.map(ApiJson)
        },
    )?;
    let n = notebooks.clone();
    router.mount(
        &FILE_COMMIT,
        move |recorder: Recorder, ApiJson(body): ApiJson<CommitNotebookFile>| async move {
            n.commit_file(&body, recorder)
                .await
                .map(ApiJson)
                .map_err(HttpError)
        },
    )
}
