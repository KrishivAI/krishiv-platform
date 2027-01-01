// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `POST /api/v1/w/{ws}/table-loads`. A preview's pages are the computes' route: its rows are a statement's.
//!
//! A load reads a volume, runs on a compute and writes a table, so its accept asks for each: READ VOLUME, RUN on
//! the compute, and the table's or the schema's grants. The run asks for the table's again.

use std::sync::Arc;

use axum::extract::Path;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use krishiv_platform_api::access::AccessCheck;
use krishiv_platform_api::audited::{Attempt, Changed, Recorder};
use krishiv_platform_api::idempotency::{self, IdempotentRequest, Reservation, StoredAnswer};
use krishiv_platform_api::openapi::{Answer, Doc, request_schema, schema};
use krishiv_platform_api::operation::{self, Operation, ResourceRef, Scope};
use krishiv_platform_api::operation_routes::workspace_of;
use krishiv_platform_api::{
    ApiJson, ApiRouter, Audit, Caller, Credential, HttpError, Method, MountError, RouteEntry,
    new_support_id,
};
use krishiv_platform_store::TenantTx;
use krishiv_platform_store::records::audit::{Object, RecordTable};
use krishiv_platform_types::log::Cause;
use krishiv_platform_types::{
    ApiError, ErrorCode, OperationId, PlatformId, TableId, VolumeId, WorkspaceId,
};
use sha2::{Digest, Sha256};
use tokio::sync::watch;
use uuid::Uuid;

use crate::api::refusal::Refusal;
use crate::iceberg::cap::Cap;
use crate::iceberg::gate::Verb;
use crate::iceberg::routes::{Caught, IcebergState, caller as caught_caller};
use crate::iceberg::trace;
use crate::table_loads::request::{Load, TableLoadRequest, Work, checked};
use crate::table_loads::run::{Job, Loads};
use crate::table_loads::runner::{LoadRunner, LoadSeat, SourceFiles};
use crate::table_loads::table::{self, api_error, internal};
use crate::table_loads::{KIND, recover};

/// `USE` on the workspace; the volume, the compute and the table are asked for in the handler, by the body.
const WORKSPACE_USE: Credential = Credential::Needs {
    verb: "use",
    resource_kind: "workspace",
};

/// `POST /api/v1/w/{ws}/table-loads`.
pub static LOAD: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/w/{ws}/table-loads",
    WORKSPACE_USE,
    Audit::Action("table.load"),
)
.phase(1)
.records_own_denials()
.preview()
.cost(1, 12)
.doc(Doc {
    operation_id: "load_table",
    summary: "Previews a CSV, JSON or Parquet file of a volume, creates a managed table from it, or appends it to a table.",
    request: Some(request_schema::<TableLoadRequest>),
    answers: &[
        Answer::json(202, "The load's operation.", schema::<Operation>),
        Answer::empty(409, "The schema already has a table of that name."),
    ],
});

/// The module's public entries.
#[must_use]
pub fn entries() -> Vec<&'static RouteEntry> {
    vec![&LOAD]
}

/// The routes' state.
#[derive(Clone)]
pub struct TableLoads {
    loads: Loads,
    runner: Arc<dyn LoadRunner>,
    access: Arc<dyn AccessCheck>,
}

impl std::fmt::Debug for TableLoads {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TableLoads")
            .field("finished", &*self.loads.finished.borrow())
            .finish_non_exhaustive()
    }
}

/// What an accept needs of its request.
struct Asked<'a> {
    caller: Caller,
    cap: &'a Cap,
    workspace_id: Uuid,
    load: &'a Load,
    support_id: &'a str,
}

impl TableLoads {
    /// The routes over `state`: `files` copies the source files, `runner` runs the loads and `access` decides on
    /// the volume.
    #[must_use]
    pub fn new(
        state: IcebergState,
        files: Arc<dyn SourceFiles>,
        runner: Arc<dyn LoadRunner>,
        access: Arc<dyn AccessCheck>,
    ) -> Self {
        let loads = Loads {
            state,
            files,
            finished: Arc::new(watch::Sender::new(0)),
        };
        Self {
            loads,
            runner,
            access,
        }
    }

    /// The count of loads that have ended, for a caller that waits for one.
    #[must_use]
    pub fn finished(&self) -> watch::Receiver<u64> {
        self.loads.finished.subscribe()
    }

    /// Ends the loads a stopped process left open; answers how many.
    ///
    /// # Errors
    /// [`recover::RecoverError`].
    pub async fn recover(&self) -> Result<u64, recover::RecoverError> {
        recover::recover(&self.loads.state, &*self.runner).await
    }

    /// The handler of [`LOAD`].
    async fn accept(
        &self,
        (caller, cap): (Caller, Cap),
        workspace_id: Uuid,
        request: TableLoadRequest,
        (recorder, reservation): (&Recorder, Option<&Reservation>),
    ) -> Result<Response, HttpError> {
        // A lost answer must not load the rows twice.
        if reservation.is_none() {
            let message = "Send an Idempotency-Key header with a load.";
            return Err(HttpError(ApiError::new(ErrorCode::InvalidRequest, message)));
        }
        let request_hash = hash(&request)?;
        let load = checked(request).map_err(HttpError)?;
        let support_id = new_support_id().to_string();
        let asked = Asked {
            caller,
            cap: &cap,
            workspace_id,
            load: &load,
            support_id: &support_id,
        };
        let allowed = match self.allowed(&asked, recorder).await {
            Ok(allowed) => Ok(allowed),
            Err(stop) => {
                if stop.error.0.code() == ErrorCode::PermissionDenied && !stop.recorded {
                    self.refused(&asked, stop.privilege, recorder).await?;
                }
                Err(stop.error)
            }
        };
        let tx = self
            .loads
            .state
            .store
            .workspace(caller.org_id, workspace_id)
            .await
            .map_err(|e| HttpError(api_error(e.into())))?;
        let mut attempt = Attempt::begin(tx).await?;
        let made = match allowed {
            Ok((seat, target)) => accept_in(attempt.tx(), &asked, target, (recorder, reservation))
                .await
                .map(|(answer, id)| (answer, id, seat))
                .map_err(HttpError),
            Err(refused) => Err(refused),
        };
        let facts = Facts::of(&load);
        let details = facts.details();
        let (answer, operation, seat) = attempt
            .end(recorder, &LOAD, &facts.changed(&details), made)
            .await?;
        let job = Job {
            caller,
            cap,
            workspace_id,
            operation_id: operation.as_uuid(),
            load,
            request_hash,
            support_id,
        };
        tokio::spawn(self.loads.clone().run(job, seat));
        Ok(answer.into_response())
    }

    /// Asks for everything the load needs: the compute's seat, and the table of an append.
    async fn allowed(
        &self,
        asked: &Asked<'_>,
        recorder: &Recorder,
    ) -> Result<(Box<dyn LoadSeat>, Option<Uuid>), Stop> {
        let (caller, workspace_id) = (asked.caller, asked.workspace_id);
        // A load starts a compute and keeps a copy, so a token that may only read or run cannot ask for one.
        if !asked.cap.covers(Verb::Write) {
            let message = "This token cannot load files: its scope must include write.";
            return Err(ApiError::permission_denied(message, serde_json::json!([])).into());
        }
        let params = [
            (
                "ws".to_owned(),
                WorkspaceId::from_uuid(workspace_id).to_string(),
            ),
            (
                "vol".to_owned(),
                VolumeId::from_uuid(asked.load.volume).to_string(),
            ),
        ];
        self.access
            .check(&caller, "read", "volume", &LOAD, &params)
            .await
            .map_err(|e| Stop {
                privilege: Some("READ VOLUME"),
                ..e.into()
            })?;
        let seat = self
            .runner
            .admit(&caller, recorder, workspace_id, &asked.load.compute)
            .await
            .map_err(|e| Stop {
                recorded: true,
                ..e.into()
            })?;
        let state = &self.loads.state;
        if asked.load.work.destination().is_some() && !seat.may_write() {
            let message = "This compute runs only statements that read.";
            return Err(ApiError::permission_denied(message, serde_json::json!([])).into());
        }
        let target = match &asked.load.work {
            Work::Preview => None,
            Work::Create(to) => {
                table::may_create(state, caller, asked.cap, workspace_id, to, asked.support_id)
                    .await
                    .map_err(api_error)?;
                None
            }
            Work::Append(to) => Some(
                table::may_append(state, caller, asked.cap, workspace_id, to, asked.support_id)
                    .await
                    .map_err(api_error)?
                    .id,
            ),
        };
        Ok((seat, target))
    }

    /// Records a refused load, on the volume it would have read.
    async fn refused(
        &self,
        asked: &Asked<'_>,
        privilege: Option<&'static str>,
        recorder: &Recorder,
    ) -> Result<(), HttpError> {
        let state = &self.loads.state;
        let (caller, workspace) = (asked.caller, asked.workspace_id);
        let recorded = async {
            let mut tx = state.store.workspace(caller.org_id, workspace).await?;
            let (kind, id) = trace::party(&mut tx, caller.principal_id).await?;
            tx.rollback().await?;
            Refusal {
                org: caller.org_id,
                workspace,
                action: "table.load",
                privilege,
                policies: &[],
                party: &(id, kind),
                kind: VolumeId::KIND.name,
                id: &VolumeId::from_uuid(asked.load.volume).to_string(),
                recorder,
            }
            .record(&state.store, state.clock.now())
            .await
        };
        recorded.await.map_err(|e| HttpError(api_error(e.into())))
    }
}

/// Why a load was not accepted, and the right whose lack stopped it when it is one right.
struct Stop {
    error: HttpError,
    privilege: Option<&'static str>,
    /// Whether who refused it has recorded that already.
    recorded: bool,
}

impl From<HttpError> for Stop {
    fn from(error: HttpError) -> Self {
        Self {
            error,
            privilege: None,
            recorded: false,
        }
    }
}

impl From<ApiError> for Stop {
    fn from(error: ApiError) -> Self {
        HttpError(error).into()
    }
}

/// The accept, in its transaction: the operation, its audit record and the stored answer.
async fn accept_in(
    tx: &mut TenantTx,
    asked: &Asked<'_>,
    target: Option<Uuid>,
    (recorder, reservation): (&Recorder, Option<&Reservation>),
) -> Result<(StoredAnswer, OperationId), ApiError> {
    let on = match target {
        Some(table) => ResourceRef::of(TableId::from_uuid(table)),
        None => ResourceRef::of(VolumeId::from_uuid(asked.load.volume)),
    };
    let caller = asked.caller;
    let scope = Scope::Workspace(asked.workspace_id);
    let made = operation::create(tx, caller.org_id, scope, KIND, on, caller.principal_id).await?;
    let id = made.id.to_string();
    let facts = Facts::of(asked.load);
    let mut details = facts.details();
    details.extend([("operation", id.as_str()), ("state", "accepted")]);
    recorder
        .record(tx, &LOAD, &facts.changed(&details))
        .await
        .map_err(|e| e.0)?;
    let body = serde_json::to_value(&made)
        .map_err(|_| internal("an operation's answer does not serialise".into()))?;
    let workspace = WorkspaceId::from_uuid(asked.workspace_id);
    let answer = StoredAnswer::new(StatusCode::ACCEPTED, body)
        .location(format!("/api/v1/w/{workspace}/operations/{id}"));
    idempotency::store_answer(tx, reservation, &answer).await?;
    Ok((answer, made.id))
}

/// What the audit log says of a load, accepted or refused.
struct Facts {
    volume: String,
    path: String,
    version: String,
    mode: &'static str,
    target: Option<String>,
}

impl Facts {
    fn of(load: &Load) -> Self {
        Self {
            volume: VolumeId::from_uuid(load.volume).to_string(),
            path: load.path.as_str().to_owned(),
            version: load.version.to_string(),
            mode: load.work.mode().name(),
            target: load.work.destination().map(|to| to.full_name()),
        }
    }

    fn details(&self) -> Vec<(&str, &str)> {
        let mut all = vec![
            ("mode", self.mode),
            ("path", self.path.as_str()),
            ("version", self.version.as_str()),
        ];
        all.extend(self.target.as_deref().map(|t| ("target", t)));
        all
    }

    fn changed<'a>(&'a self, details: &'a [(&'a str, &'a str)]) -> Changed<'a> {
        Changed {
            table: RecordTable::Workspace,
            object: Object {
                kind: VolumeId::KIND.name,
                id: Some(&self.volume),
                name: None,
            },
            changes: &[],
            details,
            compute_id: None,
        }
    }
}

fn hash(request: &TableLoadRequest) -> Result<[u8; 32], HttpError> {
    let bytes = serde_json::to_vec(request)
        .map_err(|_| HttpError(internal("a load's request does not serialise".into())))?;
    Ok(Sha256::digest(bytes).into())
}

/// Mounts [`entries`] on `router`. The router needs the access check and the idempotency middleware.
///
/// # Errors
/// [`MountError`] as [`ApiRouter::mount`].
pub fn mount_table_loads<S>(
    router: ApiRouter<S>,
    loads: &TableLoads,
) -> Result<ApiRouter<S>, MountError>
where
    S: Clone + Send + Sync + 'static,
{
    let accepts = loads.clone();
    router.mount(
        &LOAD,
        move |caught: Caught,
              Path(ws): Path<String>,
              recorder: Recorder,
              IdempotentRequest(reservation): IdempotentRequest,
              ApiJson(request): ApiJson<TableLoadRequest>| async move {
            let who = caught_caller(caught).map_err(|e| HttpError(api_error(e)))?;
            let workspace_id = workspace_of(&ws).map_err(HttpError)?;
            // A task of its own: a dropped request cannot split the accept from the run's spawn.
            tokio::spawn(async move {
                let records = (&recorder, reservation.as_ref());
                accepts.accept(who, workspace_id, request, records).await
            })
            .await
            .map_err(|e| {
                HttpError(internal(if e.is_panic() {
                    Cause::new("the load's handler panicked")
                } else {
                    Cause::new("the load's handler was cancelled")
                }))
            })?
        },
    )
}
