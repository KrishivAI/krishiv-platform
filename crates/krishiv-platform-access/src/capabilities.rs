// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `GET /api/v1/w/{ws}/me/capabilities`: which console pages are open to the caller in a workspace, which are closed and
//! why, and which kinds the caller may create there.
//!
//! **Rights come from routes.** A page stands on a route ([`Page`]); it is open when the gate would admit the caller to that
//! route. A page of the workspace's Admin area whose own route admits every member names a second route
//! ([`AlsoNeeds`]) and is open when the gate admits the caller to both. That closes the page in the menu, not its route:
//! what the route answers a member stays the route's to decide. The report asks the gate's own check ([`AccessCheck`]) and the gate's own token rule ([`capped`]) about the route's
//! declared verb, so the menu and the routes cannot disagree. Nothing is cached.
//!
//! **Who gets a report.** Whoever sees the workspace: a member, a role holder, or an organization admin (who, without
//! a membership, gets the managing pages only). For anyone else the workspace does not exist (`404`).

use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;

use axum::extract::Path;
use axum::{Extension, Json};
use krishiv_platform_api::access::{AccessCheck, capped};
use krishiv_platform_api::openapi::{Answer, Doc, schema};
use krishiv_platform_api::{
    ApiRouter, Audit, Caller, Credential, HttpError, Method, MountError, RouteEntry, TokenCap,
};
use krishiv_platform_types::{ApiError, ErrorCode};
use serde::{Deserialize, Serialize};

use crate::grant_routes::{signed_in, workspace_of};

/// What the caller may do in a workspace.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct CapabilityReport {
    /// By object kind, the verbs the caller holds on a new object of it in this workspace: `CREATE` today. A kind the
    /// caller may not create has an empty list. A kind that this release cannot create is absent.
    pub verbs: BTreeMap<String, Vec<String>>,
    /// The console pages that are open to the caller, in menu order.
    pub pages: Vec<String>,
    /// The console pages that are not, with the reason.
    pub closed: Vec<ClosedPage>,
}

/// A console page that is closed to the caller.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct ClosedPage {
    /// The page.
    pub page: String,
    /// Why it is closed.
    pub reason: ClosedReason,
}

/// Why a console page is closed; an open value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ClosedReason {
    /// The caller's roles, or the scope of the token it uses, do not cover the page.
    Role,
    /// This release does not have the page yet.
    Phase,
}

/// `GET /api/v1/w/{ws}/me/capabilities`. Every signed-in caller passes the gate; the handler decides who sees the workspace,
/// because an organization admin sees it without holding `use` on it.
pub static CAPABILITIES: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/me/capabilities",
    Credential::Needs {
        verb: "use",
        resource_kind: "principal",
    },
    Audit::ReadNotRecorded,
)
.phase(1)
.doc(Doc {
    operation_id: "get_my_capabilities",
    summary: "The console pages open to the caller in the workspace, the closed ones with a reason, and the kinds the caller may create.",
    request: None,
    answers: &[Answer::json(200, "What the caller may do.", schema::<CapabilityReport>)],
});

/// This module's route entries.
#[must_use]
pub fn entries() -> Vec<&'static RouteEntry> {
    vec![&CAPABILITIES]
}

/// A console page's id and the route it stands on; `None` when this release does not have the page.
pub type Page = (&'static str, Option<&'static RouteEntry>);

/// A page that is open only to a caller the gate also admits to this second route.
pub type AlsoNeeds = (&'static str, &'static RouteEntry);

/// An object kind and the route that creates one in a workspace.
pub type Create = (&'static str, &'static RouteEntry);

/// What [`mount_capabilities`] answers from.
#[derive(Clone)]
pub struct Capabilities {
    check: Arc<dyn AccessCheck>,
    pages: &'static [Page],
    also: &'static [AlsoNeeds],
    creates: &'static [Create],
}

impl fmt::Debug for Capabilities {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Capabilities")
            .field("pages", &self.pages.len())
            .field("also", &self.also.len())
            .field("creates", &self.creates.len())
            .finish_non_exhaustive()
    }
}

impl Capabilities {
    /// A report over `pages` and `creates`. `check` is the one the router's gate uses ([`ApiRouter::access`]).
    #[must_use]
    pub fn new(
        check: Arc<dyn AccessCheck>,
        pages: &'static [Page],
        creates: &'static [Create],
    ) -> Self {
        Self {
            check,
            pages,
            also: &[],
            creates,
        }
    }

    /// Closes each page that `also` names to a caller the gate does not admit to the route beside it.
    #[must_use]
    pub fn also_needs(mut self, also: &'static [AlsoNeeds]) -> Self {
        self.also = also;
        self
    }

    async fn report(
        &self,
        caller: &Caller,
        cap: Option<&TokenCap>,
        ws: String,
    ) -> Result<CapabilityReport, ApiError> {
        workspace_of(&ws)?;
        let params = vec![("ws".to_owned(), ws)];
        if let Some(refused) =
            cap.and_then(|cap| capped(cap, &CAPABILITIES, "use", "workspace", &params))
        {
            return Err(refused);
        }
        match self
            .check
            .check(caller, "use", "workspace", &CAPABILITIES, &params)
            .await
        {
            Ok(()) => {}
            // It sees the workspace and may not use it: an organization admin who is no member.
            Err(refused) if refused.code() == ErrorCode::PermissionDenied => {}
            Err(other) => return Err(other),
        }
        let mut asked = Asked {
            check: &*self.check,
            caller,
            cap,
            params: &params,
            answers: BTreeMap::new(),
        };
        let mut report = CapabilityReport {
            verbs: BTreeMap::new(),
            pages: Vec::new(),
            closed: Vec::new(),
        };
        for (page, entry) in self.pages {
            let reason = match entry {
                None => ClosedReason::Phase,
                Some(entry)
                    if asked.admits(entry).await? && self.also_open(&mut asked, page).await? =>
                {
                    report.pages.push((*page).to_owned());
                    continue;
                }
                Some(_) => ClosedReason::Role,
            };
            report.closed.push(ClosedPage {
                page: (*page).to_owned(),
                reason,
            });
        }
        for (kind, entry) in self.creates {
            let held = if asked.admits(entry).await? {
                vec!["CREATE".to_owned()]
            } else {
                Vec::new()
            };
            report.verbs.insert((*kind).to_owned(), held);
        }
        Ok(report)
    }

    /// Whether the gate admits the caller to every further route that `page` needs.
    async fn also_open(&self, asked: &mut Asked<'_>, page: &str) -> Result<bool, ApiError> {
        for (_, entry) in self.also.iter().filter(|(needing, _)| *needing == page) {
            if !asked.admits(entry).await? {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

/// The questions of one report; each verb on a kind is decided once.
struct Asked<'a> {
    check: &'a dyn AccessCheck,
    caller: &'a Caller,
    cap: Option<&'a TokenCap>,
    params: &'a [(String, String)],
    answers: BTreeMap<(&'static str, &'static str), bool>,
}

impl Asked<'_> {
    /// Whether the gate would admit the caller to `entry` in this workspace.
    async fn admits(&mut self, entry: &'static RouteEntry) -> Result<bool, ApiError> {
        let Credential::Needs {
            verb,
            resource_kind,
        } = entry.credential
        else {
            // The gate asks nothing of a signed-in caller here.
            return Ok(true);
        };
        // The token's rule depends on the route's method, so it is asked for each route.
        if self
            .cap
            .is_some_and(|cap| capped(cap, entry, verb, resource_kind, self.params).is_some())
        {
            return Ok(false);
        }
        if let Some(known) = self.answers.get(&(verb, resource_kind)) {
            return Ok(*known);
        }
        let admitted = match self
            .check
            .check(self.caller, verb, resource_kind, entry, self.params)
            .await
        {
            Ok(()) => true,
            Err(refused)
                if matches!(
                    refused.code(),
                    ErrorCode::PermissionDenied | ErrorCode::NotFound
                ) =>
            {
                false
            }
            Err(other) => return Err(other),
        };
        self.answers.insert((verb, resource_kind), admitted);
        Ok(admitted)
    }
}

/// Mounts [`CAPABILITIES`] on `router`, answered from `capabilities`.
///
/// # Errors
/// [`MountError`] as [`ApiRouter::mount`].
pub fn mount_capabilities<S>(
    router: ApiRouter<S>,
    capabilities: &Capabilities,
) -> Result<ApiRouter<S>, MountError>
where
    S: Clone + Send + Sync + 'static,
{
    let capabilities = capabilities.clone();
    router.mount(
        &CAPABILITIES,
        move |caller: Option<Extension<Caller>>,
              cap: Option<Extension<TokenCap>>,
              Path(ws): Path<String>| async move {
            let caller = signed_in(caller)?;
            let cap = cap.map(|Extension(cap)| cap);
            capabilities
                .report(&caller, cap.as_ref(), ws)
                .await
                .map(Json)
                .map_err(HttpError)
        },
    )
}
