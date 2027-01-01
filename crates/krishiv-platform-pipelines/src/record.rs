// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The audit records of this module, each written in the transaction of the change it tells of.
//!
//! A call that changes nothing (a `PATCH` that is empty or sends what the pipeline has, the undelete of a pipeline that
//! is there) leaves no record. A refused call's record is the access check's (`krishiv_platform_api::denials`), also for
//! a refusal of a handler here. An allowed call that then fails (a name or folder already taken, a stale `If-Match`, a
//! limit) leaves one `failed` record: the handler makes the change in an [`Attempt`] and ends it with [`By::end`]. A
//! body that is not valid is refused before the transaction and leaves none.

use axum::Extension;
use krishiv_platform_api::audited::{Attempt, Changed, Recorder};
use krishiv_platform_api::{Caller, HttpError, RouteEntry};
use krishiv_platform_store::TenantTx;
use krishiv_platform_store::records::audit::{Change, Object, RecordTable};
use krishiv_platform_types::{ApiError, ComputeId, PipelineId, PlatformId as _};
use uuid::Uuid;

use crate::checks::signed_in;

/// Who asks for a change, with what the change's record takes from the request.
pub(crate) struct By {
    pub(crate) caller: Caller,
    recorder: Recorder,
}

impl By {
    /// The signed-in caller of a request.
    pub(crate) fn of(
        caller: Option<Extension<Caller>>,
        recorder: Recorder,
    ) -> Result<Self, ApiError> {
        signed_in(caller).map(|caller| Self { caller, recorder })
    }

    /// Writes `entry`'s record of a change to the pipeline `id`, which is named `name` now.
    pub(crate) async fn pipeline(
        &self,
        tx: &mut TenantTx,
        entry: &'static RouteEntry,
        (id, name): (Uuid, &str),
        changes: &[Change<'_>],
        details: &[(&str, &str)],
    ) -> Result<(), ApiError> {
        let id = PipelineId::from_uuid(id).to_string();
        let object = Object {
            kind: "pipeline",
            id: Some(&id),
            name: Some(name),
        };
        let changed = Changed {
            table: RecordTable::Workspace,
            object,
            changes,
            details,
            compute_id: None,
        };
        self.recorder
            .record(tx, entry, &changed)
            .await
            .map_err(|HttpError(e)| e)
    }

    /// Writes `entry`'s record of a call on the compute `id`, which is named `name`.
    pub(crate) async fn compute(
        &self,
        tx: &mut TenantTx,
        entry: &'static RouteEntry,
        (id, name): (Uuid, &str),
        details: &[(&str, &str)],
    ) -> Result<(), ApiError> {
        let text = ComputeId::from_uuid(id).to_string();
        let object = Object {
            kind: "compute",
            id: Some(&text),
            name: Some(name),
        };
        let changed = Changed {
            table: RecordTable::Workspace,
            object,
            changes: &[],
            details,
            compute_id: None,
        };
        self.recorder
            .record(tx, entry, &changed)
            .await
            .map_err(|HttpError(e)| e)
    }

    /// Ends `attempt` with what the change `made`: an error leaves one `failed` record and nothing else.
    pub(crate) async fn end<T>(
        &self,
        attempt: Attempt,
        entry: &'static RouteEntry,
        object: Object<'_>,
        made: Result<T, ApiError>,
    ) -> Result<T, ApiError> {
        let on = Changed {
            table: RecordTable::Workspace,
            object,
            changes: &[],
            details: &[],
            compute_id: None,
        };
        attempt
            .end(&self.recorder, entry, &on, made.map_err(HttpError))
            .await
            .map_err(|HttpError(e)| e)
    }
}
