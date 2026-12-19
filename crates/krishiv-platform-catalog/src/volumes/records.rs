// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The audit records of the file routes. Their object is the file: its id when the change has one, its path when the
//! request knows it, and the volume in `details.volume`.

use krishiv_platform_api::audited::{Attempt, Changed, Recorder};
use krishiv_platform_api::{HttpError, RouteEntry};
use krishiv_platform_store::records::audit::{
    AuditRecord, Object, Outcome, Party, PrincipalKind, RecordTable, write_record,
};
use krishiv_platform_store::{Store, TenantTx};
use krishiv_platform_types::{
    ApiError, FileId, PersonId, PlatformId, ServicePrincipalId, VolumeId,
};
use uuid::Uuid;

use crate::volumes::route::failed;

/// The file a record is of.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Of<'a> {
    pub(crate) volume_id: Uuid,
    pub(crate) file_id: Option<Uuid>,
    pub(crate) path: Option<&'a str>,
}

/// Writes the record of `entry`'s change of `of`, in the change's own transaction.
pub(crate) async fn changed(
    tx: &mut TenantTx,
    recorder: &Recorder,
    entry: &'static RouteEntry,
    of: Of<'_>,
) -> Result<(), ApiError> {
    let file = of.file_id.map(|id| FileId::from_uuid(id).to_string());
    let volume = VolumeId::from_uuid(of.volume_id).to_string();
    recorder
        .record(
            tx,
            entry,
            &Changed {
                table: RecordTable::Workspace,
                object: object(file.as_deref(), of.path),
                changes: &[],
                details: &[("volume", &volume)],
                compute_id: None,
            },
        )
        .await
        .map_err(|e| e.0)
}

/// Commits the `failed` record of a change that was allowed and then failed with `error`, and gives what to answer
/// ([`Attempt::failed`]). A refusal and a `404` leave none.
pub(crate) async fn change_failed(
    store: &Store,
    (org_id, workspace_id): (Uuid, Uuid),
    recorder: &Recorder,
    entry: &'static RouteEntry,
    of: Of<'_>,
    error: ApiError,
) -> ApiError {
    let tx = match store.workspace(org_id, workspace_id).await {
        Ok(tx) => tx,
        // The database is gone: the change failed of the same cause as its record would.
        Err(_) => return error,
    };
    let attempt = match Attempt::begin(tx).await {
        Ok(attempt) => attempt,
        Err(HttpError(unrecorded)) => return unrecorded,
    };
    let file = of.file_id.map(|id| FileId::from_uuid(id).to_string());
    let volume = VolumeId::from_uuid(of.volume_id).to_string();
    let on = Changed {
        table: RecordTable::Workspace,
        object: object(file.as_deref(), of.path),
        changes: &[],
        details: &[("volume", &volume)],
        compute_id: None,
    };
    attempt
        .failed(recorder, entry, &on, HttpError(error))
        .await
        .0
}

/// Commits the audited read of a file by `principal_id`, of `kind` as its row says: written before the URL of the
/// bytes goes out.
pub(crate) async fn read(
    store: &Store,
    (org_id, workspace_id): (Uuid, Uuid),
    recorder: &Recorder,
    action: &str,
    (principal_id, kind): (Uuid, &str),
    of: Of<'_>,
) -> Result<(), ApiError> {
    let (kind, principal) = match kind {
        "service" => (
            PrincipalKind::Service,
            ServicePrincipalId::from_uuid(principal_id).to_string(),
        ),
        "agent" => (
            PrincipalKind::Agent,
            ServicePrincipalId::from_uuid(principal_id).to_string(),
        ),
        _ => (
            PrincipalKind::Person,
            PersonId::from_uuid(principal_id).to_string(),
        ),
    };
    let file = of.file_id.map(|id| FileId::from_uuid(id).to_string());
    let volume = VolumeId::from_uuid(of.volume_id).to_string();
    let details = [("volume", volume.as_str())];
    let mut record = AuditRecord::new(
        Uuid::new_v4(),
        RecordTable::Workspace,
        action,
        Outcome::Allowed,
    );
    recorder.fill(&mut record);
    record.principal = Some(Party {
        id: &principal,
        name: None,
        kind,
    });
    record.object = Some(object(file.as_deref(), of.path));
    record.details = &details;
    let mut tx = store
        .workspace(org_id, workspace_id)
        .await
        .map_err(failed)?;
    write_record(&mut tx, &record).await.map_err(failed)?;
    tx.commit().await.map_err(failed)
}

const fn object<'a>(id: Option<&'a str>, path: Option<&'a str>) -> Object<'a> {
    Object {
        kind: "file",
        id,
        name: path,
    }
}
