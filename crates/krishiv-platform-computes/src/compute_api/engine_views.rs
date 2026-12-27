// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What the routes that read a running engine share: the way to a member's admin service ([`MemberAdmin`]) and the
//! order of the refusals ([`ready`]).
//!
//! The order is the same for the sessions and the workload: `404` without `USE`; `403` without the right the view
//! takes (the sessions: `RUN` or `MANAGE`); `404` `KRISHIV_COMPUTE_VIEW_UNAVAILABLE` for a registered compute; `409`
//! `KRISHIV_COMPUTE_NOT_RUNNING` unless the state is `running` or `upgrading` (nothing is started); `404`
//! `KRISHIV_COMPUTE_VIEW_UNAVAILABLE` when the engine is older than the view; then the view.
//!
//! The admin service is called with the install's program certificate, which sees everybody's sessions and every
//! group's counters. What a caller may see of that is decided here, never by the engine.

use std::time::Duration;

use krishiv_platform_api::{Caller, HttpError};
use krishiv_platform_engine_client::{AdminClient, CallError};
use krishiv_platform_store::queue::housekeeping::BoxFuture;
use krishiv_platform_types::{ApiError, ComputeId, ErrorCode, PlatformId};
use serde_json::Value;
use uuid::Uuid;

use super::capabilities::views;
use super::read::found;
use super::wire::Privilege;
use super::{Cause, ComputeApi, internal};

/// `404`: the compute's engine does not have the view.
pub const KRISHIV_COMPUTE_VIEW_UNAVAILABLE: &str = "KRISHIV_COMPUTE_VIEW_UNAVAILABLE";

/// `409`: the view is read from a running engine, and the compute has none now.
pub const KRISHIV_COMPUTE_NOT_RUNNING: &str = "KRISHIV_COMPUTE_NOT_RUNNING";

/// The longest a request waits for the compute's members.
const ENGINE_TIMEOUT: Duration = Duration::from_secs(5);

/// A member whose admin service is asked.
#[derive(Debug, Clone)]
pub struct AdminMember {
    /// The member's id, which its server certificate names.
    pub id: Uuid,
    /// Where it listens, as its backend reported it.
    pub address: Option<String>,
    /// The backend's own reference to it.
    pub backend_ref: Option<Value>,
    /// The program certificates it takes, as its row records them; the one who connects reads the word.
    pub admin_trust: Option<String>,
}

/// The install's certificates: a member's admin service reached as its program, and the root its listeners' chains
/// end at. `platformd` implements it, and logs why it answers `None`.
pub trait MemberAdmin: Send + Sync {
    /// A client of `member`'s admin service; `None` when none can be made.
    fn client<'a>(&'a self, member: &'a AdminMember) -> BoxFuture<'a, Option<AdminClient>>;

    /// The install authority's root and the accepted router trust roots, as one PEM bundle; `None` when the
    /// authority cannot be read.
    fn trust_roots(&self) -> BoxFuture<'_, Option<String>>;
}

/// A compute whose engine can be asked.
pub(super) struct Ready {
    pub(super) compute_id: Uuid,
    /// The caller's rights on it, [`Privilege::Use`] among them.
    pub(super) rights: Vec<Privilege>,
    /// The member that takes new sessions first, then those that drain.
    pub(super) members: Vec<AdminMember>,
}

impl Ready {
    pub(super) fn may(&self, privilege: Privilege) -> bool {
        self.rights.contains(&privilege)
    }

    /// The member that takes new sessions ([`ready`] answers none without one).
    pub(super) fn serving(&self) -> Result<&AdminMember, HttpError> {
        self.members
            .first()
            .ok_or_else(|| internal("a compute without its member"))
    }
}

/// The compute `name`, when `view` can be read from it now; else the first refusal of the module's order.
/// `runs` says that the view takes `RUN` or `MANAGE`.
pub(super) async fn ready(
    api: &ComputeApi,
    caller: &Caller,
    workspace_id: Uuid,
    name: &str,
    view: &str,
    runs: bool,
) -> Result<Ready, HttpError> {
    let (_, compute) = found(api, caller, workspace_id, name, None).await?;
    let holds = |p| compute.privileges.contains(&p);
    if runs && !holds(Privilege::Run) && !holds(Privilege::Manage) {
        return Err(HttpError(ApiError::permission_denied(
            "You need RUN on this compute.",
            serde_json::json!([]),
        )));
    }
    if compute.backend == "registered" {
        return Err(view_unavailable(
            "The platform does not run this compute, so it cannot read this from it.",
        ));
    }
    if !matches!(compute.state.as_str(), "running" | "upgrading") {
        return Err(not_running(&compute.state));
    }
    let compute_id = compute
        .id
        .parse::<ComputeId>()
        .map_err(|_| internal("a compute's id"))?
        .as_uuid();
    let mut tx = api
        .store
        .workspace(caller.org_id, workspace_id)
        .await
        .map_err(internal)?;
    let rows = sqlx::query!(
        "SELECT id, address, backend_ref, admin_trust, engine_version, accepts_new FROM compute_members \
         WHERE org_id = $1 AND workspace_id = $2 AND compute_id = $3 AND state IN ('running', 'draining') \
         ORDER BY accepts_new DESC, id DESC",
        caller.org_id,
        workspace_id,
        compute_id,
    )
    .fetch_all(&mut *tx)
    .await
    .map_err(internal)?;
    tx.rollback().await.map_err(internal)?;
    // The state was read a moment ago: the member may have gone since.
    let Some(serving) = rows.first().filter(|m| m.accepts_new) else {
        return Err(not_running("stopping"));
    };
    if !views(serving.engine_version.as_deref())
        .get(view)
        .is_some_and(|v| v.available)
    {
        return Err(view_unavailable(
            "The compute's engine is older than this view.",
        ));
    }
    Ok(Ready {
        compute_id,
        rights: compute.privileges,
        members: rows
            .into_iter()
            .map(|m| AdminMember {
                id: m.id,
                address: m.address,
                backend_ref: m.backend_ref,
                admin_trust: m.admin_trust,
            })
            .collect(),
    })
}

fn view_unavailable(message: &str) -> HttpError {
    HttpError(
        ApiError::new(ErrorCode::NotFound, message)
            .with_class(KRISHIV_COMPUTE_VIEW_UNAVAILABLE, None)
            .with_hint("The compute's capabilities say which views it has."),
    )
}

fn not_running(state: &str) -> HttpError {
    HttpError(
        ApiError::new(
            ErrorCode::Conflict,
            format!("The compute is not running (its state is {state})."),
        )
        .with_class(KRISHIV_COMPUTE_NOT_RUNNING, None)
        .with_hint("Start the compute, then try again."),
    )
}

/// A client of `member`'s admin service.
pub(super) async fn client(
    api: &ComputeApi,
    member: &AdminMember,
) -> Result<AdminClient, HttpError> {
    let Some(engine) = &api.engine else {
        return Err(no_answer(Cause::new("no way to the members")));
    };
    engine
        .client(member)
        .await
        .ok_or_else(|| no_answer(Cause::new("no client of the member's admin service")))
}

/// Why the engine was not read.
#[derive(Debug)]
pub(super) enum Unread {
    /// The engine answered with a refusal, or did not answer.
    Call(CallError),
    /// It took longer than the request waits.
    Late,
}

impl Unread {
    pub(super) fn is(&self, class: &str) -> bool {
        matches!(self, Self::Call(CallError::Engine(e)) if e.is(class))
    }

    /// The `503` for it.
    pub(super) fn answer(&self) -> HttpError {
        no_answer(Cause::new(match self {
            Self::Late => "the member did not answer in time",
            Self::Call(CallError::Engine(_)) => "the member refused the call",
            Self::Call(_) => "the member did not answer",
        }))
    }
}

/// `call`'s answer, waited for no longer than a request may.
pub(super) async fn asked<T>(
    call: impl Future<Output = Result<T, CallError>>,
) -> Result<T, Unread> {
    match tokio::time::timeout(ENGINE_TIMEOUT, call).await {
        Ok(answer) => answer.map_err(Unread::Call),
        Err(_) => Err(Unread::Late),
    }
}

fn no_answer(cause: Cause) -> HttpError {
    HttpError(
        ApiError::new(
            ErrorCode::Unavailable,
            "The compute's engine did not answer.",
        )
        .with_hint("Try again in a moment.")
        .with_cause(cause),
    )
}
