// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `POST .../volumes/{vol}:sync` (`sync_volume`): starts a sync of a Git volume.
//!
//! It needs `write` on the volume, and a person or a service principal, as every write of a file. The lease and its
//! `volume.sync` record are committed together before the sync is started; the answer is `202`, and the result is
//! in the volume's [sync state](crate::volumes::git_sync).
//!
//! A volume that is no Git volume, or one a sync holds, is `409`; an install that runs no sync is `503`. None of
//! them leaves a record.

use std::sync::Arc;

use axum::Extension;
use axum::extract::Path;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use krishiv_platform_api::audited::{Changed, Recorder};
use krishiv_platform_api::openapi::{Answer, Doc};
use krishiv_platform_api::{
    ApiRouter, Audit, Caller, Credential, HttpError, Method, MountError, RouteEntry,
};
use krishiv_platform_store::Store;
use krishiv_platform_store::records::audit::{Object, RecordTable};
use krishiv_platform_types::{ApiError, ErrorCode, PlatformId, VolumeId};

use crate::volumes::files;
use crate::volumes::git_sync::{self, VolumeSync};
use crate::volumes::route::failed;
use crate::volumes::upload_route::{Call, to_its_end, uploader_of};

/// `POST /api/v1/w/{ws}/volumes/{vol}:sync`.
pub static SYNC_VOLUME: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/w/{ws}/volumes/{vol}:sync",
    Credential::Needs {
        verb: "write",
        resource_kind: "volume",
    },
    Audit::Action("volume.sync"),
)
.phase(2)
.doc(Doc {
    operation_id: "sync_volume",
    summary: "Starts a sync of a Git volume from its repository.",
    request: None,
    answers: &[
        Answer::empty(202, "The sync started."),
        Answer::empty(
            409,
            "The volume is no Git volume, or a sync of it is running.",
        ),
        Answer::empty(503, "This install runs no sync of Git volumes."),
    ],
});

async fn sync(
    store: &Store,
    runner: &dyn VolumeSync,
    call: &Call,
    recorder: &Recorder,
) -> Result<Response, ApiError> {
    let mut tx = store
        .workspace(call.caller.org_id, call.workspace_id)
        .await
        .map_err(failed)?;
    let volume = files::volume_at(&mut tx, call.volume_id)
        .await
        .map_err(failed)?
        .ok_or_else(ApiError::not_found)?;
    uploader_of(&mut tx, call.caller.principal_id).await?;
    if volume.volume_kind != "git" {
        return Err(ApiError::new(
            ErrorCode::Conflict,
            "Only a Git volume is synced.",
        ));
    }
    if !runner.configured() {
        return Err(ApiError::new(
            ErrorCode::Unavailable,
            "This install does not run syncs of Git volumes.",
        ));
    }
    let Some(started) = git_sync::claim(&mut tx, call.volume_id)
        .await
        .map_err(failed)?
    else {
        return Err(
            ApiError::new(ErrorCode::Conflict, "A sync of this volume is running.")
                .with_hint("Wait for it to end."),
        );
    };
    let id = VolumeId::from_uuid(call.volume_id).to_string();
    recorder
        .record(
            &mut tx,
            &SYNC_VOLUME,
            &Changed {
                table: RecordTable::Workspace,
                object: Object {
                    kind: "volume",
                    id: Some(&id),
                    name: None,
                },
                changes: &[],
                details: &[],
                compute_id: None,
            },
        )
        .await
        .map_err(|e| e.0)?;
    tx.commit().await.map_err(failed)?;
    runner.start(started);
    Ok(StatusCode::ACCEPTED.into_response())
}

/// Mounts [`SYNC_VOLUME`] on `router`, its syncs run by `runner`. The router needs the access check.
///
/// # Errors
/// [`MountError`] as [`ApiRouter::mount`].
pub fn mount<S>(
    router: ApiRouter<S>,
    store: Store,
    runner: Arc<dyn VolumeSync>,
) -> Result<ApiRouter<S>, MountError>
where
    S: Clone + Send + Sync + 'static,
{
    router.mount(
        &SYNC_VOLUME,
        move |caller: Option<Extension<Caller>>,
              Path((ws, vol)): Path<(String, String)>,
              recorder: Recorder| {
            let (store, runner) = (store.clone(), Arc::clone(&runner));
            async move {
                let call = Call::new(caller, &ws, &vol).map_err(HttpError)?;
                to_its_end(async move { sync(&store, &*runner, &call, &recorder).await }).await
            }
        },
    )
}
