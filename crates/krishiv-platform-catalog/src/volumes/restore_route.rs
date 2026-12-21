// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `POST .../volumes/{vol}/files/{path}:restore` (`restore_file`), with `write` on the volume: the file's restore to an
//! earlier version or, with `file_id`, a deleted file's undelete, over [`crate::volumes::restore`]. It answers the
//! file as `list_files` gives it, and stores that answer under the request's `Idempotency-Key` in the change's own
//! transaction. Its body runs as a task of its own, as an upload's calls do.
//!
//! It leaves `file.restore` in that transaction, or a `failed` one when an allowed restore does not happen.

use axum::Extension;
use axum::extract::Path;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use krishiv_platform_api::audited::Recorder;
use krishiv_platform_api::idempotency::{self, IdempotentRequest, Reservation, StoredAnswer};
use krishiv_platform_api::openapi::{Answer, Doc, schema};
use krishiv_platform_api::{
    ApiJson, ApiRouter, Audit, Caller, Credential, HttpError, Method, MountError, RouteEntry,
};
use krishiv_platform_ext::storage::StorageBackend;
use krishiv_platform_types::log::Cause;
use krishiv_platform_types::{ApiError, ErrorCode, PlatformId};

use crate::volumes::FilePath;
use crate::volumes::api::{FileEntry, RestoreRequest};
use crate::volumes::commit_read::CommitError;
use crate::volumes::handles::HandleError;
use crate::volumes::restore::{Restore, RestoreError, restore_open};
use crate::volumes::route::{Files, path_refusal, refused};
use crate::volumes::upload_route::{
    Call, classed, record_of, refusal as write_refusal, to_its_end, unavailable,
};
use crate::volumes::versions::VersionName;

/// `POST /api/v1/w/{ws}/volumes/{vol}/files/{path}:restore`.
pub static RESTORE_FILE: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/w/{ws}/volumes/{vol}/files/{path}:restore",
    Credential::Needs {
        verb: "write",
        resource_kind: "volume",
    },
    Audit::Action("file.restore"),
)
.phase(2)
.doc(Doc {
    operation_id: "restore_file",
    summary: "Makes an earlier version of a file its current one, or brings back a deleted file.",
    request: Some(schema::<RestoreRequest>),
    answers: &[
        Answer::json(200, "The file.", schema::<FileEntry>),
        Answer::empty(
            409,
            "The file was changed since `if_version`, the version's bytes are no longer held, the volume keeps no \
             versions, or the delete has not finished.",
        ),
    ],
});

impl<B: StorageBackend> Files<B> {
    async fn restore(
        &self,
        call: &Call,
        path: &str,
        body: RestoreRequest,
        reservation: Option<&Reservation>,
        recorder: &Recorder,
    ) -> Result<Response, ApiError> {
        let path = FilePath::new(path).map_err(|e| path_refusal(&e))?;
        match self
            .restore_at(call, &path, body, reservation, recorder)
            .await
        {
            Ok(answer) => Ok(answer),
            Err(error) => {
                let of = (None, Some(path.as_str()));
                Err(self
                    .unchanged(call, recorder, &RESTORE_FILE, of, error)
                    .await)
            }
        }
    }

    async fn restore_at(
        &self,
        call: &Call,
        path: &FilePath,
        body: RestoreRequest,
        reservation: Option<&Reservation>,
        recorder: &Recorder,
    ) -> Result<Response, ApiError> {
        let version = VersionName::parse(&body.version).ok_or_else(|| {
            refused(
                "The version is not a version's name.",
                "version",
                "is not `s` and a number, or `x` and a store's version id",
            )
        })?;
        self.opening(call, None).await?;
        let restore = Restore {
            volume_id: call.volume_id,
            path,
            file_id: body.file_id.map(|id| id.as_uuid()),
            version: &version,
            if_version: body.if_version,
            principal_id: call.caller.principal_id,
        };
        let (mut tx, file_id) = restore_open(
            &self.store,
            call.caller.org_id,
            call.workspace_id,
            self.backend.as_ref(),
            &restore,
        )
        .await
        .map_err(refusal)?;
        let answer = StoredAnswer::new(StatusCode::OK, call.file_answer(&mut tx, file_id).await?);
        record_of(&mut tx, call, recorder, &RESTORE_FILE, file_id).await?;
        idempotency::commit(tx, reservation, &answer).await?;
        Ok(answer.into_response())
    }
}

/// A restore's refusal as the API answers it. No store's text is in it.
fn refusal(error: RestoreError) -> ApiError {
    let class = error.class();
    let conflict = |message: &str| ApiError::new(ErrorCode::Conflict, message);
    let answer = match error {
        RestoreError::NotVersioned => conflict("This volume keeps no versions of its files."),
        RestoreError::VersionGone => conflict("The version's bytes are no longer held.")
            .with_hint("List the file's versions: it shows those that can be restored."),
        RestoreError::TooLarge => conflict("The version is too large to restore.")
            .with_hint("The most one restore copies is 5 GiB."),
        RestoreError::NotDeleted => conflict("The file is not deleted.")
            .with_hint("Restore it without `file_id`."),
        RestoreError::Busy => ApiError::new(
            ErrorCode::NotReady,
            "A delete or a move of a file at this path has not finished yet.",
        )
        .with_hint("Try again in a few seconds."),
        RestoreError::Commit(CommitError::Handle(HandleError::Changed)) => {
            conflict("The path's file was changed by another write.").with_hint(
                "Read the file's current version, or the files deleted at the path, then restore with that.",
            )
        }
        // The copy's answer was lost and it is not there.
        RestoreError::Commit(CommitError::HandleEmpty) => {
            return unavailable(Cause::new("a restore's copy is not in the store"));
        }
        RestoreError::Commit(e) => return write_refusal(e.into()),
    };
    classed(answer, class)
}

/// Mounts [`RESTORE_FILE`] on `router`.
pub(crate) fn mount<S, B>(
    router: ApiRouter<S>,
    files: &Files<B>,
) -> Result<ApiRouter<S>, MountError>
where
    S: Clone + Send + Sync + 'static,
    B: StorageBackend + 'static,
{
    let files = files.clone();
    router.mount(
        &RESTORE_FILE,
        move |caller: Option<Extension<Caller>>,
              Path((ws, vol, path)): Path<(String, String, String)>,
              recorder: Recorder,
              IdempotentRequest(reservation): IdempotentRequest,
              ApiJson(body): ApiJson<RestoreRequest>| async move {
            let call = Call::new(caller, &ws, &vol).map_err(HttpError)?;
            to_its_end(async move {
                files
                    .restore(&call, &path, body, reservation.as_ref(), &recorder)
                    .await
            })
            .await
        },
    )
}

#[cfg(test)]
mod tests {
    use krishiv_platform_ext::storage::StorageError;

    use super::*;

    #[test]
    fn each_refusal_has_its_code_and_class() {
        let cases = [
            (
                RestoreError::NotVersioned,
                ErrorCode::Conflict,
                Some("KRISHIV_VOLUME_NOT_VERSIONED"),
            ),
            (
                RestoreError::VersionGone,
                ErrorCode::Conflict,
                Some("KRISHIV_FILE_VERSION_GONE"),
            ),
            (
                RestoreError::TooLarge,
                ErrorCode::Conflict,
                Some("KRISHIV_FILE_TOO_LARGE_TO_MOVE"),
            ),
            (
                RestoreError::NotDeleted,
                ErrorCode::Conflict,
                Some("KRISHIV_FILE_NOT_DELETED"),
            ),
            (
                RestoreError::Busy,
                ErrorCode::NotReady,
                Some("KRISHIV_FILE_BUSY"),
            ),
            (
                HandleError::Changed.into(),
                ErrorCode::Conflict,
                Some("KRISHIV_FILE_CHANGED"),
            ),
            (HandleError::Absent.into(), ErrorCode::NotFound, None),
            (
                RestoreError::Commit(CommitError::HandleEmpty),
                ErrorCode::Unavailable,
                None,
            ),
            (
                StorageError::Refused {
                    operation: "CompleteMultipartUpload",
                    key: "o/secret-name".to_owned(),
                    status: 409,
                    code: "ConditionalRequestConflict".to_owned(),
                }
                .into(),
                ErrorCode::Unavailable,
                None,
            ),
        ];
        for (error, code, class) in cases {
            let answer = refusal(error);
            assert_eq!((answer.code(), answer.class()), (code, class));
            assert!(!format!("{answer:?}").contains("secret-name"), "{answer:?}");
        }
    }
}
