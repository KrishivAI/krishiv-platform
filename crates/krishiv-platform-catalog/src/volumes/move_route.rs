// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `POST .../volumes/{vol}/files/{path}:move` (`move_file`), with `write` on the volume: a file's move inside the
//! volume or, with a path that ends in `/`, a folder's, over [`crate::volumes::moves`]. The answer is stored under the
//! request's `Idempotency-Key` in the change's own transaction. Its body runs as a task of its own, as an upload's
//! calls do.
//!
//! It leaves `file.move` in that transaction, or a `failed` one when an allowed move does not happen. A file's record
//! names the file; a folder's names the folder's new path.
//!
//! **Not here yet:** the check of a Git working copy's folder, which comes with the Git module.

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
use krishiv_platform_types::{ApiError, ErrorCode};
use serde_json::json;

use crate::volumes::api::{MoveAnswer, MoveRequest};
use crate::volumes::commit_read::CommitError;
use crate::volumes::handles::HandleError;
use crate::volumes::moves::{MAX_FOLDER_FILES, Move, MoveError, Moving, move_open};
use crate::volumes::records;
use crate::volumes::route::{Files, path_refusal, refused};
use crate::volumes::upload_route::{
    Call, classed, record_of, refusal as write_refusal, to_its_end,
};
use crate::volumes::{FilePath, VolumePathError};

/// `POST /api/v1/w/{ws}/volumes/{vol}/files/{path}:move`.
pub static MOVE_FILE: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/w/{ws}/volumes/{vol}/files/{path}:move",
    Credential::Needs {
        verb: "write",
        resource_kind: "volume",
    },
    Audit::Action("file.move"),
)
.phase(2)
.doc(Doc {
    operation_id: "move_file",
    summary: "Moves or renames a file inside its volume or, with a path that ends in `/`, a folder of at most 1,000 \
              files.",
    request: Some(schema::<MoveRequest>),
    answers: &[
        Answer::json(200, "How many files moved, and the file when one was named.", schema::<MoveAnswer>),
        Answer::empty(
            409,
            "The file was changed since `if_version`, a file of the folder changed during the move, another file is \
             at a new path, or the file or the folder is too large. Nothing moved.",
        ),
    ],
});

/// What the request moves: both paths name a file, or both end in `/`.
fn moving(path: &str, body: &MoveRequest) -> Result<Moving, ApiError> {
    let file = |text: &str| FilePath::new(text).map_err(|e| path_refusal(&e));
    match (path.strip_suffix('/'), body.to.strip_suffix('/')) {
        (None, None) => Ok(Moving::File {
            from: file(path)?,
            to: file(&body.to)?,
            if_version: body.if_version.ok_or_else(|| {
                refused(
                    "A file's move needs the version the caller read.",
                    "if_version",
                    "is required for a file",
                )
            })?,
        }),
        (Some(from), Some(to)) => {
            if body.if_version.is_some() {
                return Err(refused(
                    "A folder has no version.",
                    "if_version",
                    "is not taken for a folder",
                ));
            }
            Ok(Moving::Folder {
                from: file(from)?,
                to: file(to)?,
            })
        }
        _ => Err(path_refusal(&VolumePathError::Invalid(
            "a folder's move has a `/` at the end of both paths, a file's at neither".to_owned(),
        ))),
    }
}

impl<B: StorageBackend + 'static> Files<B> {
    async fn move_to(
        &self,
        call: &Call,
        path: &str,
        body: &MoveRequest,
        reservation: Option<&Reservation>,
        recorder: &Recorder,
    ) -> Result<Response, ApiError> {
        let what = moving(path, body)?;
        match self
            .move_at(call, what, &body.to, reservation, recorder)
            .await
        {
            Ok(answer) => Ok(answer),
            Err(error) => {
                let of = (None, Some(path));
                Err(self.unchanged(call, recorder, &MOVE_FILE, of, error).await)
            }
        }
    }

    async fn move_at(
        &self,
        call: &Call,
        what: Moving,
        to: &str,
        reservation: Option<&Reservation>,
        recorder: &Recorder,
    ) -> Result<Response, ApiError> {
        let change = Move {
            volume_id: call.volume_id,
            what,
            principal_id: call.caller.principal_id,
        };
        self.opening(call, None).await?;
        let (mut tx, moved) = move_open(
            &self.store,
            call.caller.org_id,
            call.workspace_id,
            &self.backend,
            &change,
        )
        .await
        .map_err(refusal)?;
        let mut answer = json!({ "moved": moved.files });
        if let Some(file_id) = moved.file_id {
            answer["file"] = call.file_answer(&mut tx, file_id).await?;
            // A move that changed nothing leaves no change record (`AuditRecords::One`).
            if moved.files > 0 {
                record_of(&mut tx, call, recorder, &MOVE_FILE, file_id).await?;
            }
        } else {
            let of = records::Of {
                volume_id: call.volume_id,
                file_id: None,
                path: Some(to),
            };
            records::changed(&mut tx, recorder, &MOVE_FILE, of).await?;
        }
        let answer = StoredAnswer::new(StatusCode::OK, answer);
        idempotency::commit(tx, reservation, &answer).await?;
        Ok(answer.into_response())
    }
}

/// A move's refusal as the API answers it. No store's text is in it.
fn refusal(error: MoveError) -> ApiError {
    let class = error.class();
    let conflict = |message: String| ApiError::new(ErrorCode::Conflict, message);
    let answer = match error {
        MoveError::Path(e) => return path_refusal(&e),
        MoveError::IntoItself => refused(
            "A folder cannot move into itself.",
            "to",
            "is the folder or is inside it",
        ),
        MoveError::FolderTooLarge => conflict(format!(
            "The folder has more than {MAX_FOLDER_FILES} files."
        ))
        .with_hint("Move its sub-folders one at a time."),
        MoveError::TooLarge(path) => conflict(format!("The file `{path}` is too large to move."))
            .with_hint("The most one move copies is 5 GiB a file."),
        // `taken` tells it from `Changed`, which has the same class: the same move again cannot succeed.
        MoveError::Taken(path) => conflict(format!("Another file is at `{path}`."))
            .with_hint("Nothing was moved. Choose another path, or delete that file first.")
            .with_facts(serde_json::Map::from_iter([(
                "taken".to_owned(),
                path.into(),
            )])),
        MoveError::Commit(CommitError::Handle(HandleError::Changed)) => {
            conflict("A file was changed by another write, so nothing was moved.".to_owned())
                .with_hint("Read the file's current version, or list the folder, then move again.")
        }
        MoveError::Commit(e) => return write_refusal(e.into()),
    };
    classed(answer, class)
}

/// Mounts [`MOVE_FILE`] on `router`.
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
        &MOVE_FILE,
        move |caller: Option<Extension<Caller>>,
              Path((ws, vol, path)): Path<(String, String, String)>,
              recorder: Recorder,
              IdempotentRequest(reservation): IdempotentRequest,
              ApiJson(body): ApiJson<MoveRequest>| async move {
            let call = Call::new(caller, &ws, &vol).map_err(HttpError)?;
            to_its_end(async move {
                files
                    .move_to(&call, &path, &body, reservation.as_ref(), &recorder)
                    .await
            })
            .await
        },
    )
}

#[cfg(test)]
mod tests {
    use krishiv_platform_types::SupportId;

    use super::*;

    #[test]
    fn each_refusal_has_its_code_and_class() {
        let path = || "a/b".to_owned();
        let cases = [
            (MoveError::IntoItself, ErrorCode::InvalidRequest, None),
            (
                MoveError::FolderTooLarge,
                ErrorCode::Conflict,
                Some("KRISHIV_FOLDER_TOO_LARGE_TO_MOVE"),
            ),
            (
                MoveError::TooLarge(path()),
                ErrorCode::Conflict,
                Some("KRISHIV_FILE_TOO_LARGE_TO_MOVE"),
            ),
            (
                MoveError::Taken(path()),
                ErrorCode::Conflict,
                Some("KRISHIV_FILE_CHANGED"),
            ),
            (
                HandleError::Changed.into(),
                ErrorCode::Conflict,
                Some("KRISHIV_FILE_CHANGED"),
            ),
            (HandleError::Absent.into(), ErrorCode::NotFound, None),
            (
                HandleError::PathReserved.into(),
                ErrorCode::InvalidRequest,
                Some("KRISHIV_NAME_RESERVED"),
            ),
            (
                VolumePathError::Invalid(path()).into(),
                ErrorCode::InvalidRequest,
                Some("KRISHIV_FILE_PATH_INVALID"),
            ),
        ];
        for (error, code, class) in cases {
            let answer = refusal(error);
            assert_eq!((answer.code(), answer.class()), (code, class));
        }
    }

    #[test]
    fn only_a_taken_path_is_named_in_the_refusal() {
        let details = |e: MoveError| {
            let id = SupportId::from_bytes([1; 16]).ok()?;
            serde_json::to_value(refusal(e).into_envelope(id).error.details?).ok()
        };
        assert_eq!(
            details(MoveError::Taken("a/b".to_owned())),
            Some(serde_json::json!({ "taken": "a/b" }))
        );
        assert_eq!(details(HandleError::Changed.into()), None);
    }
}
