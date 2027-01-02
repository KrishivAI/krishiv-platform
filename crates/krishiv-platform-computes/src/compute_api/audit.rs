// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The audit record of a compute's change, written in the change's own transaction. The record of an operation's end
//! is [`crate::operations`]'.

use krishiv_platform_api::audited::{Changed, Recorder};
use krishiv_platform_api::{HttpError, RouteEntry};
use krishiv_platform_store::TenantTx;
use krishiv_platform_store::records::audit::{Change, Object, RecordTable};
use krishiv_platform_types::{ApiError, ComputeId, HiddenObject, PlatformId};

use super::internal;
use crate::claims::ComputeKey;

/// Records `entry`'s action on the compute `key`, by its stored name: the path may spell it in another case.
pub(super) async fn record(
    recorder: &Recorder,
    tx: &mut TenantTx,
    entry: &'static RouteEntry,
    key: &ComputeKey,
    changes: &[Change<'_>],
    details: &[(&str, &str)],
) -> Result<(), HttpError> {
    let name = sqlx::query_scalar!(
        "SELECT name FROM computes WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
        key.org_id,
        key.workspace_id,
        key.compute_id,
    )
    .fetch_one(&mut **tx)
    .await
    .map_err(internal)?;
    let id = ComputeId::from_uuid(key.compute_id).to_string();
    recorder
        .record(
            tx,
            entry,
            &Changed {
                table: RecordTable::Workspace,
                object: Object {
                    kind: "compute",
                    id: Some(&id),
                    name: Some(&name),
                },
                changes,
                details,
                compute_id: Some(&id),
            },
        )
        .await
}

/// What the record of a failed change names: the compute by its id, or a create's by the name it asked for.
pub(super) const fn attempted<'a>(id: Option<&'a str>, name: Option<&'a str>) -> Changed<'a> {
    Changed {
        table: RecordTable::Workspace,
        object: Object {
            kind: "compute",
            id,
            name,
        },
        changes: &[],
        details: &[],
        compute_id: id,
    }
}

/// The refusal of a caller who lacks `MANAGE` on the compute `id`, where the object asked for is another principal's:
/// answered as one that is not there, and recorded on the compute with the privilege.
pub(super) fn others(id: uuid::Uuid) -> HttpError {
    HttpError(ApiError::hidden_object(HiddenObject {
        kind: ComputeId::KIND.name,
        id: Some(ComputeId::from_uuid(id).to_string()),
        privilege: "MANAGE",
    }))
}
