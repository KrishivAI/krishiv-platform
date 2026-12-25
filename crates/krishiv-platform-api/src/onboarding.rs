// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The setup page's routes: `GET /api/v1/w/{ws}/onboarding`, the caller's five setup steps and the workspace's
//! sample, and `:dismiss` and `:restore`, which hide the page for the caller and bring it back.
//!
//! **No route sets a step.** Each is computed on read from the records the install writes anyway (the store's
//! `onboarding` module), so a `POST` or `PATCH` on the read's path is a `405`.
//!
//! **A person sees only their own steps**: `mcp_connected` and `first_query` read the caller's records, and
//! [`announce`] carries the steps of the person whose action turned one, and of nobody else.
//!
//! **The event** `onboarding.changed` is appended in the transaction of the write that turned a step, so it is
//! there exactly when the step is. Its data is the body of the read. No workspace stream is served yet: until one
//! is, a page re-reads the route.

use axum::Extension;
use axum::body::Bytes;
use axum::extract::Path;
use axum::http::StatusCode;
use jiff::Timestamp;
use krishiv_platform_store::onboarding::{self as steps, SampleState, StepName};
use krishiv_platform_store::outbox::{self, NewEvent};
use krishiv_platform_store::{Store, StoreError, TenantTx};
use krishiv_platform_types::{ApiError, ErrorCode, OperationId, PersonId, PlatformId, WorkspaceId};
use serde::Serialize;
use uuid::Uuid;

use crate::caller::Caller;
use crate::db::store_error;
use crate::extract::ApiJson;
use crate::home::rfc3339_or_null;
use crate::openapi::{Answer, Doc, schema};
use crate::operation_routes::{no_fields, signed_in, workspace_of};
use crate::respond::HttpError;
use crate::route::{Audit, Credential, Method, RouteEntry};
use crate::router::{ApiRouter, MountError};

const USE_WORKSPACE: Credential = Credential::Needs {
    verb: "use",
    resource_kind: "workspace",
};

/// `GET /api/v1/w/{ws}/onboarding`.
pub static GET_ONBOARDING: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/onboarding",
    USE_WORKSPACE,
    Audit::ReadNotRecorded,
)
.phase(1)
.doc(Doc {
    operation_id: "get_onboarding",
    summary: "The caller's setup steps in the workspace, each computed on read from the install's records, and \
              the workspace's sample. No route sets a step.",
    request: None,
    answers: &[Answer::json(
        200,
        "The caller's setup steps.",
        schema::<Onboarding>,
    )],
});

/// `POST /api/v1/w/{ws}/onboarding:dismiss`.
pub static DISMISS_ONBOARDING: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/w/{ws}/onboarding:dismiss",
    USE_WORKSPACE,
    Audit::ReadNotRecorded,
)
.phase(1)
.doc(Doc {
    operation_id: "dismiss_onboarding",
    summary: "Hides the setup page for the caller in the workspace. Sets no step.",
    request: None,
    answers: &[Answer::empty(204, "Hidden; also when it already was.")],
});

/// `POST /api/v1/w/{ws}/onboarding:restore`.
pub static RESTORE_ONBOARDING: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/w/{ws}/onboarding:restore",
    USE_WORKSPACE,
    Audit::ReadNotRecorded,
)
.phase(1)
.doc(Doc {
    operation_id: "restore_onboarding",
    summary: "Shows the caller the setup page again: undoes `:dismiss`.",
    request: None,
    answers: &[Answer::empty(204, "Shown; also when it already was.")],
});

/// The setup page's entries, which every public table includes.
#[must_use]
pub fn onboarding_entries() -> Vec<&'static RouteEntry> {
    vec![&GET_ONBOARDING, &DISMISS_ONBOARDING, &RESTORE_ONBOARDING]
}

/// A setup step's name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum OnboardingStepName {
    /// The install answers.
    Installed,
    /// The organization is there.
    Organization,
    /// The caller connected an agent.
    McpConnected,
    /// The workspace has data: a sample or a connection.
    DataConnected,
    /// The caller's first statement through an agent finished.
    FirstQuery,
}

impl From<StepName> for OnboardingStepName {
    fn from(name: StepName) -> Self {
        match name {
            StepName::Installed => Self::Installed,
            StepName::Organization => Self::Organization,
            StepName::McpConnected => Self::McpConnected,
            StepName::DataConnected => Self::DataConnected,
            StepName::FirstQuery => Self::FirstQuery,
        }
    }
}

/// One setup step.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct OnboardingStep {
    /// Its name.
    pub step: OnboardingStepName,
    /// Whether it is done.
    pub done: bool,
    /// When it was done (RFC 3339); null while it is not.
    #[serde(serialize_with = "rfc3339_or_null")]
    #[schema(value_type = Option<String>, format = DateTime, required)]
    pub at: Option<Timestamp>,
    /// The record the step reads (for people, not parsed).
    pub from: String,
}

/// Where the workspace's sample stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum OnboardingSampleState {
    /// There is none.
    Absent,
    /// Its install runs.
    Installing,
    /// It is there.
    Installed,
    /// Its last install failed.
    Failed,
}

impl From<SampleState> for OnboardingSampleState {
    fn from(state: SampleState) -> Self {
        match state {
            SampleState::Absent => Self::Absent,
            SampleState::Installing => Self::Installing,
            SampleState::Installed => Self::Installed,
            SampleState::Failed => Self::Failed,
        }
    }
}

/// The workspace's sample.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct OnboardingSample {
    /// Where it stands.
    pub state: OnboardingSampleState,
    /// The install's operation id while one runs or after it failed.
    #[schema(required, nullable)]
    pub operation: Option<String>,
}

/// The answer of `GET /api/v1/w/{ws}/onboarding`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct Onboarding {
    /// The workspace (`ws_...`).
    pub workspace_id: String,
    /// The five steps in the page's order.
    pub steps: Vec<OnboardingStep>,
    /// The workspace's sample.
    pub sample: OnboardingSample,
    /// The caller hid the page (`:dismiss`).
    pub dismissed: bool,
}

/// The setup steps of `principal`, read in the workspace transaction `tx`.
async fn body(tx: &mut TenantTx, ws: Uuid, principal: Uuid) -> Result<Onboarding, StoreError> {
    // Audit records name a person by the public id (`usr_...`).
    let person = PersonId::from_uuid(principal).to_string();
    let state = steps::onboarding_state(tx, &person).await?;
    let sample = steps::sample(tx).await?;
    let dismissed = steps::dismissed(tx, principal).await?;
    Ok(Onboarding {
        workspace_id: WorkspaceId::from_uuid(ws).to_string(),
        steps: state
            .steps
            .iter()
            .map(|s| OnboardingStep {
                step: s.step.into(),
                done: s.done(),
                at: s.at,
                from: s.step.source().to_owned(),
            })
            .collect(),
        sample: OnboardingSample {
            state: sample.state.into(),
            operation: sample
                .operation
                .map(|id| OperationId::from_uuid(id).to_string()),
        },
        dismissed,
    })
}

/// Appends [`steps::CHANGED`] for `principal`, whose write in the workspace transaction `tx` just turned a
/// step. Call it after that write and before the commit, so the event's data has the step done.
///
/// The data is this person's own page (`subject_id` is the person). Whatever sends events to a client must send
/// this kind to its subject only; webhooks refuse it.
///
/// # Errors
/// A database refusal.
pub async fn announce(tx: &mut TenantTx, ws: Uuid, principal: Uuid) -> Result<(), StoreError> {
    let person = PersonId::from_uuid(principal).to_string();
    // Before the page is read: two changes at once would else commit in another order than their `seq`.
    steps::lock_person(tx, &person).await?;
    let body = body(tx, ws, principal).await?;
    let event = NewEvent {
        id: Uuid::new_v4(),
        kind: steps::CHANGED.to_owned(),
        workspace_id: Some(ws),
        subject_type: "onboarding".to_owned(),
        subject_id: principal,
        seq: steps::next_seq(tx).await?,
        actor: serde_json::json!({ "principal_id": person }).to_string(),
        data: serde_json::json!(body).to_string(),
        schema: 1,
    };
    outbox::append(tx, &event).await
}

async fn read(store: &Store, caller: &Caller, ws: Uuid) -> Result<Onboarding, ApiError> {
    let mut tx = store
        .workspace(caller.org_id, ws)
        .await
        .map_err(store_error)?;
    let body = body(&mut tx, ws, caller.principal_id)
        .await
        .map_err(store_error)?;
    tx.rollback().await.map_err(store_error)?;
    Ok(body)
}

async fn dismiss(store: &Store, caller: &Caller, ws: Uuid) -> Result<(), ApiError> {
    let mut tx = store
        .workspace(caller.org_id, ws)
        .await
        .map_err(store_error)?;
    let kept = steps::dismiss(&mut tx, caller.principal_id)
        .await
        .map_err(store_error)?;
    if !kept {
        // The preference hangs on the caller's own member row; who is in only through a team has none.
        tx.rollback().await.map_err(store_error)?;
        return Err(ApiError::new(
            ErrorCode::Conflict,
            "The setup page can be hidden only by a member added to the workspace directly, not through a team.",
        ));
    }
    tx.commit().await.map_err(store_error)
}

async fn restore(store: &Store, caller: &Caller, ws: Uuid) -> Result<(), ApiError> {
    let mut tx = store
        .workspace(caller.org_id, ws)
        .await
        .map_err(store_error)?;
    steps::restore(&mut tx, caller.principal_id)
        .await
        .map_err(store_error)?;
    tx.commit().await.map_err(store_error)
}

/// Mounts the setup page's three routes on `router`, answered from `store`. The router needs the access check
/// ([`ApiRouter::access`]).
///
/// # Errors
/// [`MountError`] as [`ApiRouter::mount`]; [`MountError::NoAccessCheck`] without the access check.
pub fn mount_onboarding<S>(router: ApiRouter<S>, store: &Store) -> Result<ApiRouter<S>, MountError>
where
    S: Clone + Send + Sync + 'static,
{
    let (reads, hides, shows) = (store.clone(), store.clone(), store.clone());
    router
        .mount(
            &GET_ONBOARDING,
            move |caller: Option<Extension<Caller>>, Path(ws): Path<String>| async move {
                let caller = signed_in(caller).map_err(HttpError)?;
                let ws = workspace_of(&ws).map_err(HttpError)?;
                read(&reads, &caller, ws)
                    .await
                    .map(ApiJson)
                    .map_err(HttpError)
            },
        )?
        .mount(
            &DISMISS_ONBOARDING,
            move |caller: Option<Extension<Caller>>, Path(ws): Path<String>, body: Bytes| async move {
                let caller = signed_in(caller).map_err(HttpError)?;
                let ws = workspace_of(&ws).map_err(HttpError)?;
                no_fields(&body).map_err(HttpError)?;
                dismiss(&hides, &caller, ws)
                    .await
                    .map(|()| StatusCode::NO_CONTENT)
                    .map_err(HttpError)
            },
        )?
        .mount(
            &RESTORE_ONBOARDING,
            move |caller: Option<Extension<Caller>>, Path(ws): Path<String>, body: Bytes| async move {
                let caller = signed_in(caller).map_err(HttpError)?;
                let ws = workspace_of(&ws).map_err(HttpError)?;
                no_fields(&body).map_err(HttpError)?;
                restore(&shows, &caller, ws)
                    .await
                    .map(|()| StatusCode::NO_CONTENT)
                    .map_err(HttpError)
            },
        )
}
