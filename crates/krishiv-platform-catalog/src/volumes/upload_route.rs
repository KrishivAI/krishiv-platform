// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The upload routes of the files API (DI-1 C3), over [`crate::volumes::uploads`]:
//! `files:upload` (`201`, one pre-signed URL per declared part), `files:complete` (`200`, the file),
//! `files:abort` (`204`) and `GET .../uploads/{handle}` (an open upload's stored parts, and URLs for the rest). Each needs `write` on the volume, or on a folder
//! that holds the upload's path (`404` for a path the caller does not read, `403` for one it only reads); an upload's
//! later calls must be its own principal's.
//!
//! **`Idempotency-Key`.** `:complete` and `:abort` store their answer in the transaction that commits or ends the
//! handle, so a repeated request answers the same. **`files:upload` stores none:** its answer holds URLs that let
//! anyone write a part, which do not belong in the database. A repeat while the first runs is `409`; a later one
//! starts another upload. The first is never a file, and housekeeping aborts it after its 24 hours.
//!
//! Each handler's body runs as a task of its own, so a client that goes away cannot stop it between the store of
//! objects and the database.
//!
//! Each call leaves its action's record in the transaction of its change (`file.upload` with the handle's cut), or a
//! `failed` one when an allowed call does not happen. The URLs of a resumed upload leave none.

use std::future::Future;

use axum::Extension;
use axum::Json;
use axum::extract::Path;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use krishiv_platform_api::audited::Recorder;
use krishiv_platform_api::idempotency::{self, IdempotentRequest, Reservation, StoredAnswer};
use krishiv_platform_api::openapi::{Answer, Doc, schema};
use krishiv_platform_api::operation_routes::{signed_in, workspace_of};
use krishiv_platform_api::{
    ApiJson, ApiRouter, Audit, Caller, Credential, HttpError, Method, MountError, RouteEntry,
    new_support_id,
};
use krishiv_platform_ext::storage::{PartUrl, StorageBackend, StorageError};
use krishiv_platform_store::{StoreError, TenantTx};
use krishiv_platform_types::log::Cause;
use krishiv_platform_types::{
    ApiError, ErrorCode, ErrorEnvelope, FileId, FileWriteHandleId, PlatformId, VolumeId,
};
use uuid::Uuid;

use crate::quota::OverQuota;
use crate::volumes::api::{
    CompleteRequest, CompletedPart, FileEntry, HandleRequest, UploadAnswer, UploadPart,
    UploadPartUrl, UploadRequest, UploadState,
};
use crate::volumes::commit_read::{CommitError, Target};
use crate::volumes::files;
use crate::volumes::handles::HandleError;
use crate::volumes::route::{Files, entry, failed, path_refusal, refused, writers};
use crate::volumes::uploads::{self, Asker, PlanError, Start, UploadError, Uploader};
use crate::volumes::{FilePath, records};

/// The error class of an upload or a download while the store's STS has not passed its start probe.
pub const KEYS_NOT_READY_CLASS: &str = "KRISHIV_STORAGE_KEYS_NOT_READY";
/// The error class of an upload to a store that gives no part URLs (a folder).
pub const UPLOAD_UNAVAILABLE_CLASS: &str = "KRISHIV_UPLOAD_UNAVAILABLE";

/// `WRITE VOLUME`.
const WRITE_VOLUME: Credential = Credential::Needs {
    verb: "write",
    resource_kind: "volume",
};

/// `POST /api/v1/w/{ws}/volumes/{vol}/files:upload`.
pub static START_UPLOAD: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/w/{ws}/volumes/{vol}/files:upload",
    WRITE_VOLUME,
    Audit::Action("file.upload"),
)
.phase(2)
.doc(Doc {
    operation_id: "start_file_upload",
    summary: "Starts an upload of one file in declared parts, each with a URL to send it to.",
    request: Some(schema::<UploadRequest>),
    answers: &[
        Answer::json(
            201,
            "The upload's handle and its parts' URLs.",
            schema::<UploadAnswer>,
        ),
        Answer::empty(
            409,
            "The file was changed since `if_version`, or this install's storage takes no uploads.",
        ),
    ],
});

/// `POST /api/v1/w/{ws}/volumes/{vol}/files:complete`.
pub static COMPLETE_UPLOAD: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/w/{ws}/volumes/{vol}/files:complete",
    WRITE_VOLUME,
    Audit::Action("file.commit"),
)
.phase(2)
.doc(Doc {
    operation_id: "complete_file_upload",
    summary: "Makes the uploaded parts the file's current version.",
    request: Some(schema::<CompleteRequest>),
    answers: &[
        Answer::json(200, "The file.", schema::<FileEntry>),
        Answer::empty(
            409,
            "The file was changed since the upload began, or the upload has ended.",
        ),
    ],
});

/// `POST /api/v1/w/{ws}/volumes/{vol}/files:abort`.
pub static ABORT_UPLOAD: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/w/{ws}/volumes/{vol}/files:abort",
    WRITE_VOLUME,
    Audit::Action("file.upload_abort"),
)
.phase(2)
.doc(Doc {
    operation_id: "abort_file_upload",
    summary: "Ends an upload and removes its parts.",
    request: Some(schema::<HandleRequest>),
    answers: &[
        Answer::empty(204, "The upload has ended."),
        Answer::json(
            409,
            "The upload had ended already, or became the file.",
            schema::<ErrorEnvelope>,
        ),
    ],
});

/// `GET /api/v1/w/{ws}/volumes/{vol}/uploads/{handle}`. It needs `write`: its answer's URLs take parts. They reach
/// only what the recorded `file.upload` declared, so the read leaves no record of its own.
pub static GET_UPLOAD: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/volumes/{vol}/uploads/{handle}",
    WRITE_VOLUME,
    Audit::ReadNotRecorded,
)
.phase(2)
.doc(Doc {
    operation_id: "get_file_upload",
    summary: "An open upload: the parts the store holds, and a new URL for each of the others.",
    request: None,
    answers: &[
        Answer::json(200, "The upload.", schema::<UploadState>),
        Answer::empty(
            409,
            "The upload has ended, or this install's storage takes no uploads.",
        ),
    ],
});

/// The upload routes' entries.
pub(crate) fn entries() -> [&'static RouteEntry; 4] {
    [&START_UPLOAD, &COMPLETE_UPLOAD, &ABORT_UPLOAD, &GET_UPLOAD]
}

/// One call on a volume: who, where, and the support id its storage keys carry.
#[derive(Debug, Clone)]
pub(crate) struct Call {
    pub(crate) caller: Caller,
    pub(crate) workspace_id: Uuid,
    pub(crate) volume_id: Uuid,
    pub(crate) support_id: String,
}

impl Call {
    pub(crate) fn new(
        caller: Option<Extension<Caller>>,
        workspace: &str,
        volume: &str,
    ) -> Result<Self, ApiError> {
        Ok(Self {
            caller: signed_in(caller)?,
            workspace_id: workspace_of(workspace)?,
            volume_id: volume.parse::<VolumeId>()?.as_uuid(),
            support_id: new_support_id().to_string(),
        })
    }

    fn asker(&self, kind: Uploader) -> Asker<'_> {
        Asker {
            principal_id: self.caller.principal_id,
            principal_kind: kind,
            support_id: &self.support_id,
        }
    }

    fn target(&self, file_id: Uuid, handle_id: Uuid) -> Target {
        Target {
            org_id: self.caller.org_id,
            workspace_id: self.workspace_id,
            file_id,
            handle_id,
        }
    }

    /// The file a write left, as its answer gives it, read in the write's own transaction.
    pub(crate) async fn file_answer(
        &self,
        tx: &mut TenantTx,
        file_id: Uuid,
    ) -> Result<serde_json::Value, ApiError> {
        let lost = || internal(Cause::new("a committed file is not there"));
        let path = files::path_of(&mut *tx, file_id)
            .await
            .map_err(failed)?
            .and_then(|path| FilePath::new(&path).ok())
            .ok_or_else(lost)?;
        let file = files::find(&mut *tx, self.volume_id, &path)
            .await
            .map_err(failed)?
            .ok_or_else(lost)?;
        let names = writers(tx, std::slice::from_ref(&file))
            .await
            .map_err(failed)?;
        serde_json::to_value(entry(file, &names))
            .map_err(|_| internal(Cause::new("a file's answer does not serialise")))
    }
}

/// What kind of writer the principal is; refused when it is not one that writes files (uploads, restores, deletes).
pub(crate) async fn uploader_of(
    tx: &mut TenantTx,
    principal_id: Uuid,
) -> Result<Uploader, ApiError> {
    let kind: Option<String> = sqlx::query_scalar("SELECT kind FROM principals WHERE id = $1")
        .bind(principal_id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(failed)?;
    match kind.as_deref() {
        Some("person") => Ok(Uploader::Person),
        Some("service") => Ok(Uploader::ServicePrincipal),
        _ => Err(ApiError::new(
            ErrorCode::PermissionDenied,
            "Only a person or a service principal writes files.",
        )),
    }
}

impl<B: StorageBackend> Files<B> {
    /// Checks the volume is there and the caller is of a kind that writes files; with `handle`, also finds its file.
    pub(crate) async fn opening(
        &self,
        call: &Call,
        handle: Option<FileWriteHandleId>,
    ) -> Result<(Uploader, Option<Uuid>), ApiError> {
        let mut tx = self
            .store
            .workspace(call.caller.org_id, call.workspace_id)
            .await
            .map_err(failed)?;
        files::volume_at(&mut tx, call.volume_id)
            .await
            .map_err(failed)?
            .ok_or_else(ApiError::not_found)?;
        let uploader = uploader_of(&mut tx, call.caller.principal_id).await?;
        let file = match handle {
            None => None,
            Some(handle) => Some(
                uploads::file_of(&mut tx, call.volume_id, handle.as_uuid())
                    .await
                    .map_err(failed)?
                    .ok_or_else(ApiError::not_found)?,
            ),
        };
        tx.commit().await.map_err(failed)?;
        Ok((uploader, file))
    }

    /// The gate admits a writer of any folder, so the call's own path is asked here. A path the caller does not read
    /// is absent.
    async fn writes(&self, call: &Call, path: &str) -> Result<(), ApiError> {
        let (ws, vol) = (call.workspace_id, call.volume_id);
        if self.holds_at(&call.caller, "write", ws, vol, path).await? {
            return Ok(());
        }
        if self.holds_at(&call.caller, "read", ws, vol, path).await? {
            return Err(ApiError::new(
                ErrorCode::PermissionDenied,
                "You may not write this path.",
            ));
        }
        Err(ApiError::not_found())
    }

    /// [`Self::opening`] for a call that names its upload's handle.
    async fn upload(
        &self,
        call: &Call,
        handle: FileWriteHandleId,
    ) -> Result<(Uploader, Target), ApiError> {
        let (kind, file) = self.opening(call, Some(handle)).await?;
        let file = file.ok_or_else(ApiError::not_found)?;
        let mut tx = self
            .store
            .workspace(call.caller.org_id, call.workspace_id)
            .await
            .map_err(failed)?;
        let path = uploads::path_of_upload(&mut tx, call.volume_id, file)
            .await
            .map_err(failed)?;
        tx.commit().await.map_err(failed)?;
        self.writes(call, &path.ok_or_else(ApiError::not_found)?)
            .await?;
        Ok((kind, call.target(file, handle.as_uuid())))
    }

    /// The `failed` record of `entry`'s change by `call`, and what to answer.
    pub(crate) async fn unchanged(
        &self,
        call: &Call,
        recorder: &Recorder,
        entry: &'static RouteEntry,
        (file_id, path): (Option<Uuid>, Option<&str>),
        error: ApiError,
    ) -> ApiError {
        let of = records::Of {
            volume_id: call.volume_id,
            file_id,
            path,
        };
        let tenant = (call.caller.org_id, call.workspace_id);
        records::change_failed(&self.store, tenant, recorder, entry, of, error).await
    }

    async fn start_upload(
        &self,
        call: &Call,
        body: UploadRequest,
        recorder: &Recorder,
    ) -> Result<Response, ApiError> {
        let path = body.file_path().map_err(|e| path_refusal(&e))?;
        match self.start_at(call, &path, body, recorder).await {
            Ok(answer) => Ok(answer),
            Err(error) => {
                let of = (None, Some(path.as_str()));
                Err(self
                    .unchanged(call, recorder, &START_UPLOAD, of, error)
                    .await)
            }
        }
    }

    async fn start_at(
        &self,
        call: &Call,
        path: &FilePath,
        body: UploadRequest,
        recorder: &Recorder,
    ) -> Result<Response, ApiError> {
        let plan = body.plan().map_err(|e| plan_refusal(&e))?;
        let (kind, _) = self.opening(call, None).await?;
        self.writes(call, path.as_str()).await?;
        let asker = call.asker(kind);
        let start = Start {
            volume_id: call.volume_id,
            path,
            if_version: body.if_version,
            replace_head: false,
            plan: &plan,
        };
        let backend = self.backend.as_ref();
        let started = uploads::start_recorded(
            &self.store,
            (call.caller.org_id, call.workspace_id),
            backend,
            &start,
            &asker,
            Some(recorder),
        )
        .await
        .map_err(refusal)?;
        let handle = started.handle;
        let at = call.target(handle.file_id, handle.id);
        let urls = match uploads::part_urls(&self.store, backend, &at, &asker).await {
            Ok(urls) => urls,
            Err(e) => {
                // Nobody can send a part: best-effort, as housekeeping aborts what this leaves.
                let _: Result<(), UploadError> =
                    uploads::abort(&self.store, backend, &at, &asker).await;
                return Err(refusal(e));
            }
        };
        let answer = UploadAnswer {
            handle: FileWriteHandleId::from_uuid(handle.id),
            file_id: FileId::from_uuid(handle.file_id),
            expires_at: end_of(handle.expires_at_micros)?,
            parts: shown(urls),
        };
        Ok((StatusCode::CREATED, Json(answer)).into_response())
    }

    async fn upload_state(
        &self,
        call: &Call,
        handle: FileWriteHandleId,
    ) -> Result<Response, ApiError> {
        let (kind, at) = self.upload(call, handle).await?;
        let open = uploads::resume(&self.store, self.backend.as_ref(), &at, &call.asker(kind))
            .await
            .map_err(refusal)?;
        let state = UploadState {
            handle,
            file_id: FileId::from_uuid(at.file_id),
            path: open.path,
            expires_at: end_of(open.expires_at_micros)?,
            parts: open
                .parts
                .into_iter()
                .map(|p| UploadPart {
                    number: p.number,
                    size: p.size,
                    sha256: p.checksum_sha256,
                })
                .collect(),
            stored: open
                .stored
                .into_iter()
                .map(|(number, etag)| CompletedPart { number, etag })
                .collect(),
            missing: shown(open.missing),
        };
        Ok(Json(state).into_response())
    }

    async fn complete_upload(
        &self,
        call: &Call,
        body: CompleteRequest,
        reservation: Option<&Reservation>,
        recorder: &Recorder,
    ) -> Result<Response, ApiError> {
        let (kind, at) = self.upload(call, body.handle).await?;
        match self
            .complete_at(call, (kind, at), body, reservation, recorder)
            .await
        {
            Ok(answer) => Ok(answer),
            Err(error) => {
                let of = (Some(at.file_id), None);
                Err(self
                    .unchanged(call, recorder, &COMPLETE_UPLOAD, of, error)
                    .await)
            }
        }
    }

    async fn complete_at(
        &self,
        call: &Call,
        (kind, at): (Uploader, Target),
        body: CompleteRequest,
        reservation: Option<&Reservation>,
        recorder: &Recorder,
    ) -> Result<Response, ApiError> {
        let etags: Vec<(u16, String)> =
            body.parts.into_iter().map(|p| (p.number, p.etag)).collect();
        let (mut tx, done) = uploads::complete_open(
            &self.store,
            self.backend.as_ref(),
            &at,
            &call.asker(kind),
            &etags,
        )
        .await
        .map_err(refusal)?;
        let body = call.file_answer(&mut tx, done.file_id).await?;
        record_of(&mut tx, call, recorder, &COMPLETE_UPLOAD, done.file_id).await?;
        let answer = StoredAnswer::new(StatusCode::OK, body);
        idempotency::commit(tx, reservation, &answer).await?;
        Ok(answer.into_response())
    }

    async fn abort_upload(
        &self,
        call: &Call,
        body: HandleRequest,
        reservation: Option<&Reservation>,
        recorder: &Recorder,
    ) -> Result<Response, ApiError> {
        let (kind, at) = self.upload(call, body.handle).await?;
        match self.abort_at(call, (kind, at), reservation, recorder).await {
            Ok(answer) => Ok(answer),
            Err(error) => {
                let of = (Some(at.file_id), None);
                Err(self
                    .unchanged(call, recorder, &ABORT_UPLOAD, of, error)
                    .await)
            }
        }
    }

    async fn abort_at(
        &self,
        call: &Call,
        (kind, at): (Uploader, Target),
        reservation: Option<&Reservation>,
        recorder: &Recorder,
    ) -> Result<Response, ApiError> {
        let mut tx =
            uploads::abort_open(&self.store, self.backend.as_ref(), &at, &call.asker(kind))
                .await
                .map_err(refusal)?;
        record_of(&mut tx, call, recorder, &ABORT_UPLOAD, at.file_id).await?;
        let answer = StoredAnswer::without_body(StatusCode::NO_CONTENT);
        idempotency::commit(tx, reservation, &answer).await?;
        Ok(answer.into_response())
    }
}

fn shown(urls: Vec<(u16, PartUrl)>) -> Vec<UploadPartUrl> {
    urls.into_iter()
        .map(|(number, url)| UploadPartUrl {
            number,
            url: url.url,
            headers: url.headers,
        })
        .collect()
}

/// A handle's end as the API writes it.
fn end_of(micros: i64) -> Result<String, ApiError> {
    jiff::Timestamp::from_microsecond(micros)
        .map(|at| at.to_string())
        .map_err(|_| internal(Cause::new("a handle's end is not a time")))
}

/// Writes `entry`'s record of the file `file_id`, in the change's own transaction.
pub(crate) async fn record_of(
    tx: &mut TenantTx,
    call: &Call,
    recorder: &Recorder,
    entry: &'static RouteEntry,
    file_id: Uuid,
) -> Result<(), ApiError> {
    let path = files::path_of(&mut *tx, file_id).await.map_err(failed)?;
    let of = records::Of {
        volume_id: call.volume_id,
        file_id: Some(file_id),
        path: path.as_deref(),
    };
    records::changed(tx, recorder, entry, of).await
}

/// A declared plan's refusal: `400` naming the field.
fn plan_refusal(error: &PlanError) -> ApiError {
    let field = match error {
        PlanError::TooLarge { .. } | PlanError::SizeMismatch { .. } => "size",
        _ => "parts",
    };
    refused(
        "The upload's size and parts do not fit the rules of an upload.",
        field,
        &error.to_string(),
    )
    .with_class(error.class(), None)
}

/// An upload call's refusal as the API answers it. No store's text is in it.
pub(crate) fn refusal(error: UploadError) -> ApiError {
    match error {
        UploadError::Plan(e) => plan_refusal(&e),
        UploadError::Record(e) => *e,
        UploadError::Handle(e) | UploadError::Commit(CommitError::Handle(e)) => handle_refusal(e),
        UploadError::Commit(e @ CommitError::HandleEmpty) => classed(
            ApiError::new(
                ErrorCode::NotReady,
                "The uploaded parts are not in the store yet.",
            )
            .with_hint("Complete the upload again."),
            e.class(),
        ),
        // An upload's handle is tied to no Git operation, so no upload asks the Git module.
        UploadError::Commit(e @ CommitError::Git(_)) => classed(
            ApiError::new(
                ErrorCode::Internal,
                "This did not finish. Try again. If it keeps happening, send the support id to your admin.",
            ),
            e.class(),
        ),
        UploadError::Commit(e @ CommitError::TooLarge { .. }) => classed(
            refused("The file is too large.", "size", &e.to_string()),
            e.class(),
        ),
        UploadError::Storage(e) | UploadError::Commit(CommitError::Storage(e)) => {
            storage_refusal(&e)
        }
        UploadError::Store(e) | UploadError::Commit(CommitError::Store(e)) => failed(e),
    }
}

fn handle_refusal(error: HandleError) -> ApiError {
    let class = error.class();
    let answer = match error {
        HandleError::Absent => ApiError::not_found(),
        HandleError::PathReserved => refused(
            "The path is in a folder the platform keeps for itself.",
            "path",
            "is in a reserved folder",
        ),
        HandleError::Changed => ApiError::new(
            ErrorCode::Conflict,
            "The file was changed by another write.",
        )
        .with_hint("Read the file's current version, then upload again with it as `if_version`."),
        HandleError::Ended => ApiError::new(ErrorCode::Conflict, "The upload has ended.")
            .with_hint("Start another upload."),
        HandleError::ChecksumMissing => ApiError::new(
            ErrorCode::Conflict,
            "The store kept no SHA-256 of the uploaded bytes.",
        ),
        HandleError::OverQuota(e) => over_quota(&e),
        HandleError::Store(e) => failed(StoreError::from(e)),
    };
    classed(answer, class)
}

/// PL5's answer for a write over its schema's limit, with the numbers.
pub(crate) fn over_quota(over: &OverQuota) -> ApiError {
    let facts = serde_json::json!({
        "quota": "schema",
        "limit": over.limit,
        "room": over.room,
        "adding": over.adding,
    });
    let error = ApiError::new(
        ErrorCode::QuotaExceeded,
        "The file does not fit in what is left of your schema's storage.",
    )
    .with_hint(
        "Delete files you no longer need, or ask an admin of the workspace for a higher limit.",
    );
    match facts {
        serde_json::Value::Object(facts) => error.with_facts(facts),
        _ => error,
    }
}

/// What to do about a store whose URLs nobody outside the install could open.
pub(crate) const NO_PUBLIC_ADDRESS_HINT: &str = "Ask the person who runs the install to set KRISHIV_OBJECT_STORE_PUBLIC_URL to the address \
     browsers reach the object store at.";

/// The store of objects' refusal: a part it does not hold as named is the request's; a folder gives no URLs.
pub(crate) fn storage_refusal(error: &StorageError) -> ApiError {
    match error {
        StorageError::Refused { code, .. }
            if matches!(
                code.as_str(),
                "InvalidPart" | "InvalidPartOrder" | "EntityTooSmall"
            ) =>
        {
            refused(
                "The store does not hold the parts as they are named.",
                "parts",
                "a part was not sent, or its `etag` is another one",
            )
            .with_class("KRISHIV_UPLOAD_PLAN_INVALID", None)
        }
        StorageError::Unsupported { .. } => ApiError::new(
            ErrorCode::NotReady,
            "This install keeps its files in a folder, which takes no uploads.",
        )
        .with_class(UPLOAD_UNAVAILABLE_CLASS, None)
        .with_hint("Ask the person who runs the install to give it an object store."),
        StorageError::NoPublicAddress { .. } => ApiError::new(
            ErrorCode::NotReady,
            "The public address of this install's object store is not set, so it gives no upload URLs.",
        )
        .with_class(UPLOAD_UNAVAILABLE_CLASS, None)
        .with_hint(NO_PUBLIC_ADDRESS_HINT),
        StorageError::Refused { status, .. } => unavailable(
            Cause::new("the object store refused with HTTP ").number(usize::from(*status)),
        ),
        StorageError::Io { source, .. } => {
            unavailable(Cause::new("the object store: ").io_kind(source.kind()))
        }
        StorageError::NotProbed => ApiError::new(
            ErrorCode::Unavailable,
            "This install's object store does not give keys yet. Try again.",
        )
        .with_class(KEYS_NOT_READY_CLASS, None)
        .with_hint("If it lasts, ask the person who runs the install to look for `volume_keys_not_ready` in the server's log.")
        .with_cause(Cause::new("the store's STS has not passed its start probe")),
        StorageError::TooManyCuts { retry_after } => ApiError::new(
            ErrorCode::RateLimited,
            "Too many files were asked for at once. Wait, then try again.",
        )
        .with_retry_after(
            u32::try_from(retry_after.as_secs() + u64::from(retry_after.subsec_nanos() > 0))
                .unwrap_or(u32::MAX)
                .max(1),
        ),
        StorageError::NotRecorded { .. } => {
            unavailable(Cause::new("a key's record could not be written"))
        }
        _ => internal(Cause::new("the object store's call was not one it takes")),
    }
}

pub(crate) fn classed(error: ApiError, class: Option<&'static str>) -> ApiError {
    match class {
        Some(class) => error.with_class(class, None),
        None => error,
    }
}

pub(crate) fn unavailable(cause: Cause) -> ApiError {
    ApiError::new(
        ErrorCode::Unavailable,
        "The store that holds the files did not answer. Try again.",
    )
    .with_cause(cause)
}

pub(crate) fn internal(cause: Cause) -> ApiError {
    ApiError::new(
        ErrorCode::Internal,
        "This did not finish. Try again. If it keeps happening, send the support id to your admin.",
    )
    .with_cause(cause)
}

/// Runs a handler's body to its end, whatever the client does.
pub(crate) async fn to_its_end<F>(run: F) -> Result<Response, HttpError>
where
    F: Future<Output = Result<Response, ApiError>> + Send + 'static,
{
    tokio::spawn(run)
        .await
        .map_err(|_| HttpError(internal(Cause::new("an upload's handler did not end"))))?
        .map_err(HttpError)
}

/// Mounts [`entries`] on `router`, answered from `files`. The router needs the access check and, for the requests'
/// keys, the idempotency middleware.
pub(crate) fn mount<S, B>(
    router: ApiRouter<S>,
    files: &Files<B>,
) -> Result<ApiRouter<S>, MountError>
where
    S: Clone + Send + Sync + 'static,
    B: StorageBackend + 'static,
{
    let (start, complete, abort) = (files.clone(), files.clone(), files.clone());
    let state = files.clone();
    router
        .mount(
            &START_UPLOAD,
            move |caller: Option<Extension<Caller>>,
                  Path((ws, vol)): Path<(String, String)>,
                  recorder: Recorder,
                  ApiJson(body): ApiJson<UploadRequest>| async move {
                let call = Call::new(caller, &ws, &vol).map_err(HttpError)?;
                to_its_end(async move { start.start_upload(&call, body, &recorder).await }).await
            },
        )?
        .mount(
            &COMPLETE_UPLOAD,
            move |caller: Option<Extension<Caller>>,
                  Path((ws, vol)): Path<(String, String)>,
                  recorder: Recorder,
                  IdempotentRequest(reservation): IdempotentRequest,
                  ApiJson(body): ApiJson<CompleteRequest>| async move {
                let call = Call::new(caller, &ws, &vol).map_err(HttpError)?;
                to_its_end(async move {
                    complete
                        .complete_upload(&call, body, reservation.as_ref(), &recorder)
                        .await
                })
                .await
            },
        )?
        .mount(
            &ABORT_UPLOAD,
            move |caller: Option<Extension<Caller>>,
                  Path((ws, vol)): Path<(String, String)>,
                  recorder: Recorder,
                  IdempotentRequest(reservation): IdempotentRequest,
                  ApiJson(body): ApiJson<HandleRequest>| async move {
                let call = Call::new(caller, &ws, &vol).map_err(HttpError)?;
                to_its_end(async move {
                    abort
                        .abort_upload(&call, body, reservation.as_ref(), &recorder)
                        .await
                })
                .await
            },
        )?
        .mount(
            &GET_UPLOAD,
            move |caller: Option<Extension<Caller>>,
                  Path((ws, vol, handle)): Path<(String, String, String)>| async move {
                let call = Call::new(caller, &ws, &vol).map_err(HttpError)?;
                let handle = handle
                    .parse::<FileWriteHandleId>()
                    .map_err(|e| HttpError(e.into()))?;
                state.upload_state(&call, handle).await.map_err(HttpError)
            },
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store_said(status: u16, code: &str) -> UploadError {
        UploadError::Storage(StorageError::Refused {
            operation: "CompleteMultipartUpload",
            key: "o/secret-name".to_owned(),
            status,
            code: code.to_owned(),
        })
    }

    #[test]
    fn each_refusal_has_its_code_and_class_and_no_key() {
        let io = StorageError::Io {
            key: "o/secret-name".to_owned(),
            source: std::io::Error::other("o/secret-name"),
        };
        let too_large = CommitError::TooLarge { size: 2, limit: 1 };
        let cases = [
            (
                store_said(400, "InvalidPart"),
                ErrorCode::InvalidRequest,
                Some("KRISHIV_UPLOAD_PLAN_INVALID"),
            ),
            (store_said(503, "SlowDown"), ErrorCode::Unavailable, None),
            (io.into(), ErrorCode::Unavailable, None),
            (
                StorageError::NotRecorded {
                    prefix: "o/secret-name".to_owned(),
                    source: "o/secret-name".into(),
                }
                .into(),
                ErrorCode::Unavailable,
                None,
            ),
            (
                StorageError::NotProbed.into(),
                ErrorCode::Unavailable,
                Some("KRISHIV_STORAGE_KEYS_NOT_READY"),
            ),
            (
                StorageError::TooManyCuts {
                    retry_after: std::time::Duration::from_millis(1_200),
                }
                .into(),
                ErrorCode::RateLimited,
                None,
            ),
            (
                StorageError::SourceGone {
                    key: "o/secret-name".to_owned(),
                }
                .into(),
                ErrorCode::Internal,
                None,
            ),
            (
                CommitError::HandleEmpty.into(),
                ErrorCode::NotReady,
                Some("KRISHIV_FILE_HANDLE_EMPTY"),
            ),
            (
                too_large.into(),
                ErrorCode::InvalidRequest,
                Some("KRISHIV_FILE_TOO_LARGE"),
            ),
            (
                HandleError::OverQuota(OverQuota {
                    limit: 5,
                    room: 1,
                    adding: 2,
                })
                .into(),
                ErrorCode::QuotaExceeded,
                None,
            ),
            (
                HandleError::ChecksumMissing.into(),
                ErrorCode::Conflict,
                Some("KRISHIV_FILE_CHECKSUM_MISSING"),
            ),
            (
                HandleError::Store(sqlx::Error::PoolClosed).into(),
                ErrorCode::Internal,
                None,
            ),
            (
                StoreError::Schema("x".to_owned()).into(),
                ErrorCode::Internal,
                None,
            ),
        ];
        for (error, code, class) in cases {
            let answer = refusal(error);
            assert_eq!((answer.code(), answer.class()), (code, class));
            let wait = (code == ErrorCode::RateLimited).then_some(2);
            assert_eq!(answer.retry_after(), wait);
            assert!(!format!("{answer:?}").contains("secret-name"), "{answer:?}");
        }
    }
}
