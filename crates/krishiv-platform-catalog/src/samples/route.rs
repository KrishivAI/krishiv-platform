// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `POST /api/v1/w/{ws}/samples:install` (AO1-5): the console's "Load sample data" button. It needs
//! `create-catalog` on the workspace, takes no fields, and answers by the workspace's `sample_installs` row
//! ([`record`]), read and claimed under the install's lock:
//!
//! - none, or `failed`: a new `sample.install` operation and the row `installing`, in one transaction with the
//!   request's idempotency answer; `202` with the operation and its `Location`. The install then runs in the
//!   background (`Samples::run`): it removes what a failed install made ([`remove`]), installs
//!   ([`install`]), and ends the row and the operation in one transaction;
//! - `installing`: `202` with that install's operation, so a second click never makes a second copy;
//! - `installed`: `409 conflict` while one of its tables is live ([`record::live`]); once a person dropped them
//!   all, the sample is absent again and the click is a new install (removal of the sample is the catalog's drop).
//!
//! A new install is refused with `409` and [`CATALOG_TAKEN_CLASS`] when the workspace has a live catalog
//! `samples` that the row does not name (a person's own); a run that meets one made meanwhile fails with that
//! class. A run that meets a person's schema `tpch` or table of a sample's name inside the catalog fails with
//! [`NAME_TAKEN_CLASS`], also a `conflict` saying what to rename or drop. When an earlier install's removal kept its schema or catalog (a person's table is in it), the retry
//! installs into them ([`install`]'s `kept`).
//!
//! The handler's body runs as a task of its own, so a client that goes away cannot stop it between the claim and
//! the spawn of the run. The run ends the row and the operation even when its start fails, retrying the ending
//! transaction; an install a stopped `platformd` left `installing` is ended by [`crate::samples::sweep`].
//!
//! A retry by another principal with `create-catalog` removes what the first person's failed install made, with
//! no check on those objects beyond their being empty of anyone else's: they are the sample's, made by the
//! install for the workspace.
//!
//! **Audit:** a click that is taken leaves a `sample.install` record with the operation's id, also when it answers
//! with the install in flight; the operation's end leaves its own, whoever ends it (the run or the sweep).
//! A successful install's end also writes the installer's `onboarding.changed` event.

use std::sync::Arc;

use axum::Extension;
use axum::body::Bytes;
use axum::extract::Path;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use krishiv_platform_api::audited::{Attempt, Changed, Recorder, record_operation_end};
use krishiv_platform_api::idempotency::{self, IdempotentRequest, Reservation, StoredAnswer};
use krishiv_platform_api::onboarding::announce;
use krishiv_platform_api::openapi::{Answer, Doc, schema};
use krishiv_platform_api::operation::{self, Operation, Outcome, ResourceRef, Scope};
use krishiv_platform_api::operation_routes::{no_fields, signed_in, workspace_of};
use krishiv_platform_api::{
    ApiRouter, Audit, Caller, Credential, HttpError, Method, MountError, RouteEntry, new_support_id,
};
use krishiv_platform_store::records::audit::{Object, RecordTable};
use krishiv_platform_store::{StoreError, TenantTx};
use krishiv_platform_types::log::Cause;
use krishiv_platform_types::{ApiError, ErrorCode, OperationId, PlatformId, WorkspaceId};
use tokio::sync::watch;
use uuid::Uuid;

use crate::iceberg::address::CatalogRef;
use crate::iceberg::error::IcebergError;
use crate::iceberg::routes::{IcebergState, Notice};
use crate::iceberg::store;
use crate::samples::install::{InstallFailed, Installed, SampleData, install};
use crate::samples::record::{self, CATALOG_TAKEN_CLASS, FAILED_CLASS, NAME_TAKEN_CLASS, State};
use crate::samples::remove::remove;
use crate::samples::tpch;

/// How often the run tries the transaction that ends the row and the operation, and the wait before each retry.
const END_TRIES: [u64; 3] = [0, 250, 2_000];

/// The operation kind of an install.
pub const KIND: &str = "sample.install";

/// `CREATE CATALOG` on the workspace: the install makes catalog `samples`.
const CREATE_CATALOG: Credential = Credential::Needs {
    verb: "create-catalog",
    resource_kind: "workspace",
};

/// `POST /api/v1/w/{ws}/samples:install`.
pub static SAMPLES_INSTALL: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/w/{ws}/samples:install",
    CREATE_CATALOG,
    Audit::Action("sample.install"),
)
.phase(1)
.doc(Doc {
    operation_id: "install_samples",
    summary: "Installs the bundled sample data (TPC-H at scale 0.1) as catalog `samples`, schema `tpch`.",
    request: None,
    answers: &[
        Answer::json(
            202,
            "The install's operation: a new one, or the one already running.",
            schema::<Operation>,
        ),
        Answer::empty(
            409,
            "The sample data is already installed, or the workspace has another catalog named `samples`.",
        ),
    ],
});

/// The catalog module's public entries.
#[must_use]
pub fn entries() -> Vec<&'static RouteEntry> {
    vec![&SAMPLES_INSTALL]
}

/// The route's state: the Iceberg side the install writes through and the bundle.
#[derive(Clone)]
pub struct Samples {
    state: IcebergState,
    data: Arc<dyn SampleData>,
    finished: Arc<watch::Sender<u64>>,
}

impl std::fmt::Debug for Samples {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Samples")
            .field("finished", &*self.finished.borrow())
            .finish_non_exhaustive()
    }
}

impl Samples {
    /// The route over `state` and the image's bundle `data`.
    #[must_use]
    pub fn new(state: IcebergState, data: Arc<dyn SampleData>) -> Self {
        Self {
            state,
            data,
            finished: Arc::new(watch::Sender::new(0)),
        }
    }

    /// The count of background runs that have ended, for a caller that waits for one.
    #[must_use]
    pub fn finished(&self) -> watch::Receiver<u64> {
        self.finished.subscribe()
    }

    async fn begin(&self, caller: Caller, workspace_id: Uuid) -> Result<TenantTx, ApiError> {
        self.state
            .store
            .workspace(caller.org_id, workspace_id)
            .await
            .map_err(|e| internal(db_cause(e)))
    }

    /// The handler, after the access check.
    async fn install(
        &self,
        caller: Caller,
        workspace_id: Uuid,
        (recorder, reservation): (&Recorder, Option<&Reservation>),
    ) -> Result<Response, ApiError> {
        let tx = self.begin(caller, workspace_id).await?;
        let mut attempt = Attempt::begin(tx).await.map_err(|e| e.0)?;
        let made = self
            .install_in(attempt.tx(), caller, workspace_id, (recorder, reservation))
            .await;
        let workspace = WorkspaceId::from_uuid(workspace_id).to_string();
        let on = Changed {
            table: RecordTable::Workspace,
            object: Object {
                kind: WorkspaceId::KIND.name,
                id: Some(&workspace),
                name: None,
            },
            changes: &[],
            details: &[],
            compute_id: None,
        };
        let (answer, operation, prior) = attempt
            .end(recorder, &SAMPLES_INSTALL, &on, made.map_err(HttpError))
            .await
            .map_err(|e| e.0)?;
        if let Some(prior) = prior {
            let run = self.clone();
            tokio::spawn(async move {
                run.run(caller, workspace_id, operation.as_uuid(), prior)
                    .await;
            });
        }
        Ok(answer.into_response())
    }

    /// The accept, in its transaction: the answer, its operation and, when this request started it, what a failed
    /// install left to remove.
    async fn install_in(
        &self,
        tx: &mut TenantTx,
        caller: Caller,
        workspace_id: Uuid,
        (recorder, reservation): (&Recorder, Option<&Reservation>),
    ) -> Result<(StoredAnswer, OperationId, Option<Option<Installed>>), ApiError> {
        let scope = Scope::Workspace(workspace_id);
        let found = record::lock(tx, workspace_id)
            .await
            .map_err(|e| internal(db_cause(e)))?;
        let installed = match &found {
            Some(r) if r.state == State::Installed => record::live(tx, r.made.as_ref())
                .await
                .map_err(|e| internal(db_cause(e)))?,
            _ => false,
        };
        let (operation, prior) = match found {
            Some(_) if installed => {
                return Err(ApiError::new(
                    ErrorCode::Conflict,
                    "The sample data is already installed.",
                ));
            }
            Some(r) if r.state == State::Installing => {
                let id = OperationId::from_uuid(r.operation_id);
                (operation::get(tx, scope, id).await?, None)
            }
            found => {
                let prior = found.and_then(|r| r.made);
                taken(tx, prior.as_ref()).await?;
                let made = operation::create(
                    tx,
                    caller.org_id,
                    scope,
                    KIND,
                    ResourceRef::of(WorkspaceId::from_uuid(workspace_id)),
                    caller.principal_id,
                )
                .await?;
                record::claim(
                    tx,
                    caller.org_id,
                    workspace_id,
                    made.id.as_uuid(),
                    caller.principal_id,
                )
                .await
                .map_err(|e| internal(db_cause(e)))?;
                (made, Some(prior))
            }
        };
        recorder
            .record(
                tx,
                &SAMPLES_INSTALL,
                &Changed {
                    table: RecordTable::Workspace,
                    object: Object {
                        kind: WorkspaceId::KIND.name,
                        id: Some(&WorkspaceId::from_uuid(workspace_id).to_string()),
                        name: None,
                    },
                    changes: &[],
                    details: &[
                        ("operation", &operation.id.to_string()),
                        ("state", "accepted"),
                    ],
                    compute_id: None,
                },
            )
            .await
            .map_err(|e| e.0)?;
        let body = serde_json::to_value(&operation)
            .map_err(|_| internal("an operation's answer does not serialise".into()))?;
        let location = format!(
            "/api/v1/w/{}/operations/{}",
            WorkspaceId::from_uuid(workspace_id),
            operation.id
        );
        let answer = StoredAnswer::new(StatusCode::ACCEPTED, body).location(location);
        idempotency::store_answer(tx, reservation, &answer).await?;
        Ok((answer, operation.id, prior))
    }

    /// The install's run: start the operation, remove what a failed install made, install, then end the row and
    /// the operation in one transaction (failed when the start failed), tried [`END_TRIES`] times. A store that
    /// still fails is a notice line; the row and the operation then stay as they were for the sweep.
    async fn run(
        &self,
        caller: Caller,
        workspace_id: Uuid,
        operation_id: Uuid,
        prior: Option<Installed>,
    ) {
        if let Err(e) = self
            .run_steps(caller, workspace_id, operation_id, prior)
            .await
        {
            let mut cause = Cause::new("operation ")
                .plain(&operation_id.to_string())
                .words(": ")
                .words(e.code().as_str());
            if let Some(inner) = e.cause() {
                cause = cause.words(": ").cause(inner);
            }
            (self.state.notices)(&Notice {
                event: "sample.install_stopped",
                workspace_id: Some(workspace_id),
                trace_id: None,
                class: None,
                cause,
            });
        }
        self.finished.send_modify(|n| *n += 1);
    }

    async fn run_steps(
        &self,
        caller: Caller,
        workspace_id: Uuid,
        operation_id: Uuid,
        prior: Option<Installed>,
    ) -> Result<(), ApiError> {
        let support_id = new_support_id().to_string();
        let outcome = match self.start(caller, workspace_id, operation_id).await {
            Ok(()) => {
                self.remove_and_install(caller, workspace_id, operation_id, prior, &support_id)
                    .await
            }
            Err(e) => Err(Stopped::failed(format!(
                "the operation's start: {}",
                e.message()
            ))),
        };
        let mut last = None;
        for wait in END_TRIES {
            tokio::time::sleep(std::time::Duration::from_millis(wait)).await;
            match self
                .end(caller, workspace_id, operation_id, &outcome, &support_id)
                .await
            {
                Ok(()) => {
                    last = None;
                    break;
                }
                Err(e) => last = Some(e),
            }
        }
        if let Some(e) = last {
            return Err(e);
        }
        if let Err(stopped) = &outcome {
            // The stopped cause is the operation's public message (stored on the operation), which can name a
            // table: the line keeps only its length.
            (self.state.notices)(&Notice {
                event: "sample.install_failed",
                workspace_id: Some(workspace_id),
                trace_id: Some(support_id.clone()),
                class: Some(stopped.class),
                cause: Cause::new("operation ")
                    .plain(&operation_id.to_string())
                    .words(": ")
                    .plain(&stopped.cause),
            });
        }
        Ok(())
    }

    async fn start(
        &self,
        caller: Caller,
        workspace_id: Uuid,
        operation_id: Uuid,
    ) -> Result<(), ApiError> {
        let mut tx = self.begin(caller, workspace_id).await?;
        operation::start(
            &mut tx,
            Scope::Workspace(workspace_id),
            OperationId::from_uuid(operation_id),
        )
        .await?;
        tx.commit().await.map_err(|e| internal(db_cause(e)))
    }

    async fn remove_and_install(
        &self,
        caller: Caller,
        workspace_id: Uuid,
        operation_id: Uuid,
        prior: Option<Installed>,
        support_id: &str,
    ) -> Result<Installed, Stopped> {
        if let Some(prior) = &prior {
            self.remove_prior(caller, workspace_id, prior)
                .await
                .map_err(Stopped::failed)?;
        }
        install(
            &self.state,
            &caller,
            workspace_id,
            operation_id,
            self.data.as_ref(),
            support_id,
            prior.as_ref(),
        )
        .await
        .map_err(|InstallFailed { error, .. }| Stopped::from_error(&error))
    }

    /// Ends the row and the operation in one transaction.
    async fn end(
        &self,
        caller: Caller,
        workspace_id: Uuid,
        operation_id: Uuid,
        outcome: &Result<Installed, Stopped>,
        support_id: &str,
    ) -> Result<(), ApiError> {
        let mut tx = self.begin(caller, workspace_id).await?;
        let (row, ended) = match outcome {
            Ok(made) => (Ok(made), Outcome::Succeeded(None)),
            Err(stopped) => (
                Err(stopped.class),
                Outcome::Failed(failure(stopped.class, support_id)),
            ),
        };
        record::finish(&mut tx, workspace_id, operation_id, row)
            .await
            .map_err(|e| internal(db_cause(e)))?;
        let scope = Scope::Workspace(workspace_id);
        match operation::finish(&mut tx, scope, OperationId::from_uuid(operation_id), &ended).await
        {
            Ok(operation) => {
                record_operation_end(&mut tx, scope, &operation, &ended, None).await?;
                // The step is the workspace's; the event is the installer's, and others see it on their next read.
                if outcome.is_ok() {
                    announce(&mut tx, workspace_id, caller.principal_id)
                        .await
                        .map_err(|e| internal(db_cause(e)))?;
                }
            }
            // Already ended (a sweep, or an earlier try whose commit was answered with an error).
            Err(e) if e.code() == ErrorCode::NotReady || e.code() == ErrorCode::NotFound => {}
            Err(e) => return Err(e),
        }
        tx.commit().await.map_err(|e| internal(db_cause(e)))
    }

    async fn remove_prior(
        &self,
        caller: Caller,
        workspace_id: Uuid,
        prior: &Installed,
    ) -> Result<(), String> {
        let mut tx = self
            .begin(caller, workspace_id)
            .await
            .map_err(|e| e.to_string())?;
        remove(&mut tx, prior, caller.principal_id, self.state.trash_micros)
            .await
            .map_err(|e| e.to_string())?;
        tx.commit().await.map_err(|e| e.to_string())
    }
}

/// Why a run did not install: the class it records and the cause for the notice line.
#[derive(Debug)]
struct Stopped {
    class: &'static str,
    cause: String,
}

impl Stopped {
    fn failed(cause: String) -> Self {
        Self {
            class: FAILED_CLASS,
            cause,
        }
    }

    fn from_error(error: &IcebergError) -> Self {
        let class = match error {
            IcebergError::CatalogExists(_) => CATALOG_TAKEN_CLASS,
            IcebergError::NamespaceExists(_) | IcebergError::TableExists(_) => NAME_TAKEN_CLASS,
            _ => FAILED_CLASS,
        };
        Self {
            class,
            cause: format!("{error:?}"),
        }
    }
}

/// The failed operation's error object of `class`: [`CATALOG_TAKEN_CLASS`] and [`NAME_TAKEN_CLASS`] are a `conflict` that says what to
/// rename or drop; anything else is `internal` with [`FAILED_CLASS`], its cause only in the notice line the support id finds.
pub(crate) fn failure(class: &str, support_id: &str) -> serde_json::Value {
    if class == CATALOG_TAKEN_CLASS {
        return serde_json::json!({
            "code": ErrorCode::Conflict,
            "class": CATALOG_TAKEN_CLASS,
            "message": TAKEN_MESSAGE,
            "hint": TAKEN_HINT,
            "support_id": support_id,
        });
    }
    if class == NAME_TAKEN_CLASS {
        return serde_json::json!({
            "code": ErrorCode::Conflict,
            "class": NAME_TAKEN_CLASS,
            "message": NAME_TAKEN_MESSAGE,
            "hint": NAME_TAKEN_HINT,
            "support_id": support_id,
        });
    }
    serde_json::json!({
        "code": ErrorCode::Internal,
        "class": FAILED_CLASS,
        "message": "The sample data could not be installed.",
        "hint": "Load it again; what the failed install made is removed first.",
        "support_id": support_id,
    })
}

const TAKEN_MESSAGE: &str = "The workspace already has a catalog named `samples`.";
const TAKEN_HINT: &str = "Rename or drop the catalog `samples`, then load the sample data again.";
const NAME_TAKEN_MESSAGE: &str =
    "The catalog `samples` holds a schema or table of yours under one of the sample's names.";
const NAME_TAKEN_HINT: &str = "Rename or drop your schema `samples.tpch`, or your table in it named customer, \
     lineitem, nation, orders, part, partsupp, region or supplier, then load the sample data again.";

/// Refuses a new install while a live catalog `samples` other than the one `prior` names exists.
async fn taken(conn: &mut TenantTx, prior: Option<&Installed>) -> Result<(), ApiError> {
    let found = store::resolve_catalog(conn, &CatalogRef::Named(tpch::CATALOG.to_owned()))
        .await
        .map_err(|e| internal(db_cause(e)))?;
    match found {
        Some(c) if prior.is_none_or(|p| p.catalog_id != c.id) => {
            Err(ApiError::new(ErrorCode::Conflict, TAKEN_MESSAGE)
                .with_class(CATALOG_TAKEN_CLASS, None)
                .with_hint(TAKEN_HINT))
        }
        _ => Ok(()),
    }
}

fn internal(cause: Cause) -> ApiError {
    ApiError::new(
        ErrorCode::Internal,
        "This did not finish. Try again. If it keeps happening, send the support id to your admin.",
    )
    .with_cause(cause)
}

/// A store's or the driver's failure, without its text.
fn db_cause(error: impl Into<StoreError>) -> Cause {
    krishiv_platform_api::store_cause(&error.into())
}

/// Mounts [`SAMPLES_INSTALL`] on `router`, answered from `samples`. The router needs the access check and, for
/// the request's key, the idempotency middleware.
///
/// # Errors
/// [`MountError`] as [`ApiRouter::mount`].
pub fn mount_samples<S>(router: ApiRouter<S>, samples: &Samples) -> Result<ApiRouter<S>, MountError>
where
    S: Clone + Send + Sync + 'static,
{
    let samples = samples.clone();
    router.mount(
        &SAMPLES_INSTALL,
        move |caller: Option<Extension<Caller>>,
              Path(ws): Path<String>,
              recorder: Recorder,
              IdempotentRequest(reservation): IdempotentRequest,
              body: Bytes| async move {
            let caller = signed_in(caller).map_err(HttpError)?;
            no_fields(&body).map_err(HttpError)?;
            let workspace_id = workspace_of(&ws).map_err(HttpError)?;
            // A task of its own: a dropped request cannot split the claim from the run's spawn.
            let run = samples.clone();
            tokio::spawn(async move {
                run.install(caller, workspace_id, (&recorder, reservation.as_ref()))
                    .await
            })
            .await
            .map_err(|e| {
                HttpError(internal(if e.is_panic() {
                    Cause::new("the install's handler panicked")
                } else {
                    Cause::new("the install's handler was cancelled")
                }))
            })?
            .map_err(HttpError)
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failure_says_what_to_do_and_keeps_its_cause() {
        let error = internal(Cause::new("a cause"));
        assert_eq!(error.code(), ErrorCode::Internal);
        assert_eq!(
            error.message(),
            "This did not finish. Try again. If it keeps happening, send the support id to your admin."
        );
        assert_eq!(error.cause().map(Cause::as_str), Some("a cause"));
    }
}
