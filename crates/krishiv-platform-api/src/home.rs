// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The workspace's home (API1-6): `GET /api/v1/w/{ws}/home`, the one call of the console's Home page: the
//! caller's recent items, their failed runs, the first-steps progress and the `default` compute's summary.
//!
//! **Sections:** this crate is layer 2 and cannot read the modules' tables (computes, jobs, notebooks are layer 3),
//! so each module that has something for Home implements [`HomeSection`] and `platformd` hands the sections to
//! [`Home::section`]. The handler reads the first steps itself (the store's onboarding state), then runs every
//! section in the **same** read transaction of the workspace, rolls it back, and answers: one snapshot, one
//! connection, no write.
//!
//! **First steps** are the three per-person steps of the onboarding state: connect from the laptop
//! (`mcp_connected`), bring data (`data_connected`: a sample or a connection) and run a query (`first_query`);
//! `installed` and `organization` are setup's and done before anyone sees Home. The steps read the caller's
//! audit records by the person's public id (`usr_...`).
//!
//! **These are's steps as they are written today, and Home does not widen them**: `first_query` is done only
//! by a finished `mcp_statement.run` record, so a query run in the SQL editor (CO6's first-run path) does not
//! tick it; a console statement leaves no durable record to count (`console_statements` rows are removed an
//! hour after their end, so an `EXISTS` over them would un-tick the step). `data_connected` is never done
//! until CAT-A / AO1-5 write its record (the store's `onboarding` module says the same). So Home shows at most
//! 2 of 3 until then; records this reading.
//!
//! **Not yet filled:** failed runs (jobs are not on main) and notebooks: `failed_runs` is empty until the jobs
//! module adds a section. Price an hour is cloud's (CO7) and absent here.

use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use axum::Extension;
use axum::extract::Path;
use jiff::Timestamp;
use krishiv_platform_store::onboarding::{self, StepName};
use krishiv_platform_store::{Store, StoreError, TenantTx};
use krishiv_platform_types::{ApiError, ErrorCode, PersonId, PlatformId, WorkspaceId};
use serde::{Serialize, Serializer};

use crate::caller::Caller;
use crate::db::store_error;
use crate::extract::ApiJson;
use crate::openapi::{Answer, Doc, schema};
use crate::respond::HttpError;
use crate::route::{Audit, Credential, Method, RouteEntry};
use crate::router::{ApiRouter, MountError};

/// How many recent items Home answers, newest first, across every section.
pub const RECENT_LIMIT: usize = 10;

/// The first steps Home counts ("first steps 1 of 3", CO6).
pub const FIRST_STEPS: [StepName; 3] = [
    StepName::McpConnected,
    StepName::DataConnected,
    StepName::FirstQuery,
];

/// `GET /api/v1/w/{ws}/home`.
pub static GET_HOME: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/home",
    Credential::Needs {
        verb: "use",
        resource_kind: "workspace",
    },
    Audit::ReadNotRecorded,
)
.phase(1)
.doc(Doc {
    operation_id: "get_home",
    summary: "The workspace's home: the caller's recent items and failed runs, the first steps, the `default` \
              compute.",
    request: None,
    answers: &[Answer::json(
        200,
        "The caller's home in the workspace.",
        schema::<HomeBody>,
    )],
});

/// The home resource's entries, which every public table includes.
#[must_use]
pub fn home_entries() -> Vec<&'static RouteEntry> {
    vec![&GET_HOME]
}

/// What a recent item is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum RecentKind {
    /// A statement the caller ran.
    Query,
    /// A notebook the caller opened.
    Notebook,
    /// A run of a job the caller owns.
    Run,
}

/// One recent item.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct RecentItem {
    /// What it is.
    pub kind: RecentKind,
    /// Its id, in its own resource's form.
    pub id: String,
    /// Its state, in its own resource's words (`succeeded`, `failed`).
    pub state: String,
    /// When it last moved (RFC 3339): the end, else when it was asked.
    #[serde(serialize_with = "rfc3339")]
    #[schema(value_type = String, format = DateTime)]
    pub at: Timestamp,
}

/// One first step.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct FirstStep {
    /// The step's name (`mcp_connected`, `data_connected`, `first_query`).
    pub step: String,
    /// When it was done (RFC 3339); null while it is not.
    #[serde(serialize_with = "rfc3339_or_null")]
    #[schema(value_type = Option<String>, format = DateTime)]
    pub at: Option<Timestamp>,
}

/// The first-steps progress ("first steps 1 of 3").
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct FirstSteps {
    /// How many steps are done.
    pub done: u8,
    /// How many steps there are (3).
    pub total: u8,
    /// The steps, in the page's order.
    pub steps: Vec<FirstStep>,
}

/// The `default` compute's summary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct HomeCompute {
    /// Its name (`default`).
    pub name: String,
    /// The console's state (`running`, `stopped`, `starting`, ...).
    pub state: String,
    /// Its size.
    pub size: String,
    /// The idle stop in seconds; null is always on.
    pub idle_timeout_seconds: Option<u32>,
}

/// The answer of `GET /api/v1/w/{ws}/home`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct HomeBody {
    /// The workspace (`ws_...`).
    pub workspace_id: String,
    /// The caller's recent queries, notebooks and runs, newest first, at most [`RECENT_LIMIT`].
    pub recent: Vec<RecentItem>,
    /// The failed runs of jobs the caller owns, newest first.
    pub failed_runs: Vec<RecentItem>,
    /// The first-steps progress.
    pub first_steps: FirstSteps,
    /// The `default` compute; null when the workspace has none.
    pub compute: Option<HomeCompute>,
}

fn rfc3339<S: Serializer>(at: &Timestamp, s: S) -> Result<S::Ok, S::Error> {
    s.collect_str(at)
}

#[expect(
    clippy::ref_option,
    reason = "serde's serialize_with passes the field by reference"
)]
pub(crate) fn rfc3339_or_null<S: Serializer>(
    at: &Option<Timestamp>,
    s: S,
) -> Result<S::Ok, S::Error> {
    match at {
        Some(at) => s.collect_str(at),
        None => s.serialize_none(),
    }
}

/// The future a [`HomeSection`] answers with.
pub type SectionFuture<'a> = Pin<Box<dyn Future<Output = Result<(), StoreError>> + Send + 'a>>;

/// A module's part of Home: it reads its own tables in the workspace transaction `tx` and adds to `body`.
pub trait HomeSection: Send + Sync + 'static {
    /// Adds the module's part for `caller` to `body`: recent items (the handler sorts and cuts them), failed runs,
    /// the compute. `tx` is the workspace's read transaction, rolled back after the last section.
    ///
    /// # Errors
    /// A database refusal; the whole answer is then `500`.
    fn fill<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        caller: &'a Caller,
        body: &'a mut HomeBody,
    ) -> SectionFuture<'a>;
}

impl fmt::Debug for dyn HomeSection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("HomeSection")
    }
}

/// The home resource: the store and the modules' sections.
#[derive(Debug, Clone)]
pub struct Home {
    store: Store,
    sections: Vec<Arc<dyn HomeSection>>,
}

impl Home {
    /// Over `store`, with no section: the first steps only.
    #[must_use]
    pub const fn new(store: Store) -> Self {
        Self {
            store,
            sections: Vec::new(),
        }
    }

    /// Adds a module's section; sections run in the order they are added.
    #[must_use]
    pub fn section(mut self, section: Arc<dyn HomeSection>) -> Self {
        self.sections.push(section);
        self
    }

    /// The caller's home in the workspace `ws`.
    ///
    /// # Errors
    /// `500` when the store refuses.
    pub async fn read(&self, caller: &Caller, ws: WorkspaceId) -> Result<HomeBody, ApiError> {
        let mut tx = self
            .store
            .workspace(caller.org_id, ws.as_uuid())
            .await
            .map_err(store_error)?;
        // Audit records name a person by the public id (`usr_...`); Home is a person's page.
        let person = PersonId::from_uuid(caller.principal_id).to_string();
        let state = onboarding::onboarding_state(&mut tx, &person)
            .await
            .map_err(store_error)?;
        let steps: Vec<FirstStep> = FIRST_STEPS
            .iter()
            .map(|name| FirstStep {
                step: name.as_str().to_owned(),
                at: state
                    .steps
                    .iter()
                    .find(|s| s.step == *name)
                    .and_then(|s| s.at),
            })
            .collect();
        let done = steps.iter().filter(|s| s.at.is_some()).count();
        let mut body = HomeBody {
            workspace_id: ws.to_string(),
            recent: Vec::new(),
            failed_runs: Vec::new(),
            first_steps: FirstSteps {
                done: u8::try_from(done).unwrap_or(u8::MAX),
                total: u8::try_from(FIRST_STEPS.len()).unwrap_or(u8::MAX),
                steps,
            },
            compute: None,
        };
        for section in &self.sections {
            section
                .fill(&mut tx, caller, &mut body)
                .await
                .map_err(store_error)?;
        }
        tx.rollback().await.map_err(store_error)?;
        newest_first(&mut body.recent);
        body.recent.truncate(RECENT_LIMIT);
        newest_first(&mut body.failed_runs);
        Ok(body)
    }
}

/// Newest first; equal times by kind then id, so the order never depends on the sections' order.
fn newest_first(items: &mut [RecentItem]) {
    items.sort_by(|a, b| {
        b.at.cmp(&a.at)
            .then_with(|| (a.kind as u8).cmp(&(b.kind as u8)))
            .then_with(|| a.id.cmp(&b.id))
    });
}

fn workspace_of(text: &str) -> Result<WorkspaceId, ApiError> {
    text.parse::<WorkspaceId>()
        .map_err(|_| ApiError::not_found().with_cause(crate::not_a_workspace_id(text)))
}

fn signed_in(caller: Option<Extension<Caller>>) -> Result<Caller, ApiError> {
    caller
        .map(|Extension(c)| c)
        .ok_or_else(|| ApiError::new(ErrorCode::Unauthenticated, "Sign in to continue."))
}

/// Mounts [`GET_HOME`] on `router`, answered from `home`. The router needs the access check
/// ([`ApiRouter::access`]).
///
/// # Errors
/// [`MountError`] as [`ApiRouter::mount`]; [`MountError::NoAccessCheck`] without the access check.
pub fn mount_home<S>(router: ApiRouter<S>, home: &Home) -> Result<ApiRouter<S>, MountError>
where
    S: Clone + Send + Sync + 'static,
{
    let home = home.clone();
    router.mount(
        &GET_HOME,
        move |caller: Option<Extension<Caller>>, Path(ws): Path<String>| async move {
            let caller = signed_in(caller).map_err(HttpError)?;
            let ws = workspace_of(&ws).map_err(HttpError)?;
            home.read(&caller, ws).await.map(ApiJson).map_err(HttpError)
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(kind: RecentKind, id: &str, at_s: i64) -> RecentItem {
        RecentItem {
            kind,
            id: id.to_owned(),
            state: "succeeded".to_owned(),
            at: Timestamp::from_second(at_s).unwrap_or(Timestamp::UNIX_EPOCH),
        }
    }

    #[test]
    fn newest_first_breaks_ties_by_kind_then_id() {
        let mut items = vec![
            item(RecentKind::Run, "r", 5),
            item(RecentKind::Query, "b", 5),
            item(RecentKind::Query, "a", 5),
            item(RecentKind::Notebook, "n", 9),
        ];
        newest_first(&mut items);
        let order: Vec<&str> = items.iter().map(|i| i.id.as_str()).collect();
        assert_eq!(order, ["n", "a", "b", "r"]);
    }

    #[test]
    fn an_item_answers_rfc3339_and_a_step_null() -> Result<(), serde_json::Error> {
        let v = serde_json::to_value(item(RecentKind::Query, "q", 0))?;
        assert_eq!(v["at"], "1970-01-01T00:00:00Z");
        assert_eq!(v["kind"], "query");
        let step = serde_json::to_value(FirstStep {
            step: "first_query".to_owned(),
            at: None,
        })?;
        assert!(step["at"].is_null());
        Ok(())
    }

    #[test]
    fn a_bad_workspace_is_not_found() {
        let e = workspace_of("op_00000000000000000000000000").err();
        assert_eq!(e.map(|e| e.code()), Some(ErrorCode::NotFound));
    }
}
