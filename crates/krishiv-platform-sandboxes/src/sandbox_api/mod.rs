// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The public API of a workspace's sandboxes: list, get and `:stop`.
//!
//! A sandbox is made by the feature that needs one (a notebook, a run), so there is no route that makes one. A person
//! sees and stops the sandboxes whose code runs with their own rights; who manages the workspace sees and stops all
//! of them. To anybody else a sandbox is hidden, which answers as one that does not exist.

use std::fmt;
use std::sync::Arc;

use axum::extract::FromRef;
use krishiv_platform_api::openapi::{Answer, Doc, schema};
use krishiv_platform_api::operation::Operation;
use krishiv_platform_api::{
    ApiRouter, Audit, Caller, Credential, HttpError, Method, MountError, QueryParam, RouteEntry,
    database_cause, store_cause,
};
use krishiv_platform_store::queue::housekeeping::BoxFuture;
use krishiv_platform_store::{Store, StoreError};
use krishiv_platform_types::clock::Clock;
use krishiv_platform_types::log::Cause;
use krishiv_platform_types::{ApiError, ErrorCode, WorkspaceId};
use uuid::Uuid;

mod act;
mod read;
mod shown;
mod wire;

pub use act::STOP_KIND;
pub use wire::{Sandbox, SandboxEnd, SandboxFor, SandboxList, SandboxPrincipal, SandboxTrouble};

const WORKSPACE_USE: Credential = Credential::Needs {
    verb: "use",
    resource_kind: "workspace",
};

/// The words `?profile=` takes.
const PROFILES: [&str; 2] = ["session", "task"];

/// The words `?state=` takes.
const STATES: [&str; 7] = [
    "requested",
    "starting",
    "running",
    "stopping",
    "destroyed",
    "refused",
    "failed",
];

/// `GET …/sandboxes`.
pub static LIST: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/sandboxes",
    WORKSPACE_USE,
    Audit::ReadNotRecorded,
)
.phase(1)
.cost(1, 4)
.lists(&["created_at descending", "id"])
.query(&[
    QueryParam::one_of(
        "profile",
        "Only sandboxes of this profile: a notebook's `session` or a run's `task`.",
        &PROFILES,
    ),
    QueryParam::optional(
        "owner",
        "Only sandboxes whose code runs with the rights of this person or service principal, by its id.",
    ),
    QueryParam::one_of("state", "Only sandboxes in this state.", &STATES),
])
.doc(Doc {
    operation_id: "list_sandboxes",
    summary: "The workspace's sandboxes, newest first: the caller's own, or all of them for who manages the workspace.",
    request: None,
    answers: &[Answer::json(200, "One page of sandboxes.", schema::<SandboxList>)],
});

/// `GET …/sandboxes/{sandbox}`.
pub static GET: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/sandboxes/{sandbox}",
    WORKSPACE_USE,
    Audit::ReadNotRecorded,
)
.phase(1)
.cost(1, 2)
.doc(Doc {
    operation_id: "get_sandbox",
    summary: "One sandbox.",
    request: None,
    answers: &[Answer::json(200, "The sandbox.", schema::<Sandbox>)],
});

/// `POST …/sandboxes/{sandbox}:stop`.
pub static STOP: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/w/{ws}/sandboxes/{sandbox}:stop",
    WORKSPACE_USE,
    Audit::Action("sandbox.stop"),
)
.phase(1)
.cost(1, 4)
.doc(Doc {
    operation_id: "stop_sandbox",
    summary: "Stop a sandbox. Its code is ended and its files are deleted; the operation ends when it is gone.",
    request: None,
    answers: &[Answer::json(202, "The stop's operation.", schema::<Operation>)],
});

/// Who manages a workspace, asked of the module that knows its grants.
pub trait SandboxAccess: Send + Sync {
    /// Whether `caller` has `MANAGE` on the workspace.
    fn manages<'a>(
        &'a self,
        caller: &'a Caller,
        workspace: WorkspaceId,
    ) -> BoxFuture<'a, Result<bool, ApiError>>;
}

/// What the routes work with.
#[derive(Clone)]
pub struct SandboxApi {
    store: Store,
    access: Arc<dyn SandboxAccess>,
    clock: Arc<dyn Clock>,
}

impl fmt::Debug for SandboxApi {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SandboxApi").finish_non_exhaustive()
    }
}

impl SandboxApi {
    /// The routes' state. `clock` is the manager's own.
    #[must_use]
    pub fn new(store: Store, access: Arc<dyn SandboxAccess>, clock: Arc<dyn Clock>) -> Self {
        Self {
            store,
            access,
            clock,
        }
    }
}

/// Every route of this module.
#[must_use]
pub fn entries() -> Vec<&'static RouteEntry> {
    vec![&LIST, &GET, &STOP]
}

/// Adds the routes to the public listener's router.
///
/// # Errors
/// [`MountError`] when an entry is not in the router's table.
pub fn mount<S>(router: ApiRouter<S>) -> Result<ApiRouter<S>, MountError>
where
    S: Clone + Send + Sync + 'static,
    SandboxApi: FromRef<S>,
{
    router
        .mount(&LIST, read::list)?
        .mount(&GET, read::get)?
        .mount(&STOP, act::stop)
}

/// The signed-in caller the frame found.
fn caller(caught: Option<axum::Extension<Caller>>) -> Result<Caller, HttpError> {
    caught.map(|axum::Extension(c)| c).ok_or_else(|| {
        HttpError(ApiError::new(
            ErrorCode::Unauthenticated,
            "Sign in to read or stop sandboxes.",
        ))
    })
}

fn invalid(message: impl Into<String>) -> HttpError {
    HttpError(ApiError::new(ErrorCode::InvalidRequest, message))
}

fn workspace(text: &str) -> Result<WorkspaceId, HttpError> {
    text.parse().map_err(|e| invalid(format!("{e}")))
}

/// A failure on our side: the answer has no detail, the error line keeps the cause.
fn server(failure: impl Failure) -> ApiError {
    ApiError::new(ErrorCode::Internal, "Something went wrong on our side.")
        .with_cause(failure.cause())
}

/// A failure's cause, without the failure's own text (which may hold a stored value).
trait Failure {
    fn cause(&self) -> Cause;
}

impl Failure for &'static str {
    fn cause(&self) -> Cause {
        Cause::new(self)
    }
}

impl Failure for StoreError {
    fn cause(&self) -> Cause {
        store_cause(self)
    }
}

impl Failure for sqlx::Error {
    fn cause(&self) -> Cause {
        database_cause(self)
    }
}

/// The uuid a page token holds as text.
fn uuid_of(value: &serde_json::Value) -> Option<Uuid> {
    value.as_str().and_then(|text| text.parse().ok())
}

#[cfg(test)]
mod tests {
    use krishiv_platform_api::sandboxes::SandboxState as S;
    use krishiv_platform_sandbox_backend::Profile;

    use super::*;
    use crate::{row, state};

    #[test]
    fn the_filters_take_every_word_the_table_holds() {
        let states = [
            S::Requested,
            S::Starting,
            S::Running,
            S::Stopping,
            S::Destroyed,
            S::Refused,
            S::Failed,
        ];
        assert_eq!(states.map(state::word), STATES);
        let profiles: Vec<_> = Profile::ALL.iter().map(|p| row::profile_word(*p)).collect();
        assert_eq!(profiles, PROFILES);
    }
}
