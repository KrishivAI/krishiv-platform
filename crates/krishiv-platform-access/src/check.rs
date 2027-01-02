// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The full access check of `platformd serve` (queue row ID1-6 part 3, 5 and 8): [`DecisionCheck`] decides a
//! route through [`Cache::decide_many`] (grants, teams, roles, ownership, the 5-second cache) when it can name
//! the route's object as a path, and through [`RoleCheck`] (ID1-6a) when it cannot.
//!
//! **Why a resolver per kind.** The decision is per node: [`Role::gives`](crate::decision::Role::gives) gives a
//! viewer `RUN` on a `compute` node, not on the workspace, so deciding every route on the path `[workspace]`
//! would deny what [`RoleCheck`] allows. Each route kind whose object can be named registers a [`Resolve`],
//! which turns the path's parameters into the object's path from its workspace down, owners included (rule 4's
//! ownership step reads them). The kind `workspace` resolves without a read ([`WorkspacePath`]); a module owning
//! another kind (computes, jobs, catalogs) registers its own when it is composed in `platformd`.
//!
//! **What goes to [`RoleCheck`]**, unchanged: a route under `/api/v1/org/` (the organization's rules, section 4
//! rule 2), the kind `principal` (the caller's own), a route that names no workspace (`{ws}`), a kind with no
//! resolver, and a verb word the decision has no [`Verb`] for (a route verb such as `cancel` or `export`). So
//! registering a resolver is the only way a route moves to the full decision, and a route nobody resolves keeps
//! today's answer.
//!
//! **The verb `create`** is decided as `CREATE <kind>` on the workspace for the kinds made directly in it
//! ([`created_in_workspace`]), whether or not the kind has a resolver: the new object has no path yet.
//!
//! **The kind `object`** ([`BODY_OBJECT`]) names an object the request's body or query gives, which the gate
//! cannot read: on a `{ws}` route it is decided as `use` on the workspace, whatever the route's verb, and the
//! handler decides that verb on the object itself, uncached ([`crate::grant_routes`]).
//!
//! **The answer.** A `{ws}` that is not a workspace id, a resolver that finds no object, or a
//! [`Outcome::Hidden`] decision is `404` (hidden means absent, rule 5); [`Outcome::Denied`] and
//! [`Outcome::Inactive`] are `403`. With [`DecisionCheck::with_requests`], a denied object that access can be asked
//! for is named in the `403` with its owner (`details.access_request`); a `404` never carries a detail.
//!
//! **An absent object costs what a hidden one does** (section 8's row "response time does not tell the two
//! apart"; *mine): when the resolver finds no object, the check still decides the route's verb on the workspace's
//! node (the same [`Cache::decide_many`] read) and then answers `404` whatever that decision says. So both
//! answers are one resolver read and one decision, and the `404` bodies are equal.

use std::collections::HashMap;
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use krishiv_platform_api::access::{AccessCheck, CheckFuture, HoldsCheck, HoldsFuture};
use krishiv_platform_api::{Caller, RouteEntry};
use krishiv_platform_store::{Store, StoreError};
use krishiv_platform_types::{ApiError, ErrorCode, PlatformId, WorkspaceId};
use uuid::Uuid;

use crate::cache::Cache;
use crate::decide::{RoleCheck, failure, is_org_route};
use crate::decision::{Kind, Node, Outcome, Verb};
use crate::grant_routes::GrantRoutes;

/// The future a [`Resolve`] answers with: the object's path, or `None` when there is no such object.
pub type ResolveFuture<'a> =
    Pin<Box<dyn Future<Output = Result<Option<Vec<Node>>, StoreError>> + Send + 'a>>;

/// Names a route's object as a path from its workspace down.
pub trait Resolve: Send + Sync + 'static {
    /// The path of the object that `params` (the route's path parameters, as the frame's gate gives them) name in
    /// `workspace` of `org`; `path[0]` is the workspace's node. `None` when no such object exists (or a parameter
    /// does not parse): the route answers `404`.
    ///
    /// # Errors
    /// The store read's.
    fn resolve<'a>(
        &'a self,
        store: &'a Store,
        org: Uuid,
        workspace: Uuid,
        params: &'a [(String, String)],
    ) -> ResolveFuture<'a>;
}

impl fmt::Debug for dyn Resolve {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Resolve")
    }
}

/// The kind `workspace`: the path is the workspace's node alone (a workspace has no owner column).
#[derive(Debug, Clone, Copy, Default)]
pub struct WorkspacePath;

impl Resolve for WorkspacePath {
    fn resolve<'a>(
        &'a self,
        _store: &'a Store,
        _org: Uuid,
        workspace: Uuid,
        _params: &'a [(String, String)],
    ) -> ResolveFuture<'a> {
        Box::pin(async move { Ok(Some(vec![workspace_node(workspace)])) })
    }
}

/// The root node of a path in `workspace`.
#[must_use]
pub fn workspace_node(workspace: Uuid) -> Node {
    Node {
        kind: Kind::Workspace,
        id: workspace.to_string(),
        owner: None,
    }
}

/// The path an absent object is decided on: the workspace's node and a node of the route's kind carrying the
/// asked ids (owner `None`). Each asked id has a cache key of its own, as a hidden object's own path does, so a
/// cached answer for one made-up id does not make the next made-up id cheaper than a hidden one (section 8, "response
/// time does not tell the two apart"). A kind with no word of its own (`object`, `compute`) stands in as a table.
#[must_use]
pub fn stand_in(workspace: Uuid, resource_kind: &str, params: &[(String, String)]) -> Vec<Node> {
    let id = params
        .iter()
        .filter(|(name, _)| name != "ws")
        .map(|(_, value)| value.as_str())
        .collect::<Vec<_>>()
        .join("/");
    vec![
        workspace_node(workspace),
        Node {
            kind: Kind::from_word(resource_kind).unwrap_or(Kind::Table),
            id,
            owner: None,
        },
    ]
}

/// The decision's verb for a route's verb word, when it has one. `create` needs the route's kind as well
/// ([`created_in_workspace`]), so it maps to none here.
#[must_use]
pub fn verb_of(word: &str) -> Option<Verb> {
    Some(match word {
        "use" => Verb::Use,
        "read" => Verb::Read,
        "write" => Verb::Write,
        "run" => Verb::Run,
        "run_code" => Verb::RunCode,
        "manage" => Verb::Manage,
        _ => return None,
    })
}

/// The kind a route with the verb `create` makes directly in the workspace: the decision is `CREATE <kind>` on the
/// workspace's node, since the new object has no path yet. `None` for a word that names no such kind (an object of
/// a catalog or a schema is made by a grant on that parent, which the route's kind alone does not name).
#[must_use]
pub fn created_in_workspace(resource_kind: &str) -> Option<Kind> {
    Kind::from_word(resource_kind).filter(|kind| {
        matches!(
            kind,
            Kind::Catalog
                | Kind::Connection
                | Kind::Compute
                | Kind::Job
                | Kind::Pipeline
                | Kind::Alert
                | Kind::App
                | Kind::Project
                | Kind::Branch
                | Kind::SavedQuery
                | Kind::Dashboard
                | Kind::Tag
        )
    })
}

/// The route kind of an object the request's body or query names (`…/grants`): the gate decides `use` on the
/// workspace (it sees no body), and the handler decides the route's verb on the named object
/// ([`crate::grant_routes`]).
pub const BODY_OBJECT: &str = "object";

/// The full access check: [`Cache::decide_many`] for the kinds with a [`Resolve`], [`RoleCheck`] for the rest
/// (the module doc).
#[derive(Debug)]
pub struct DecisionCheck {
    store: Store,
    cache: Arc<Cache>,
    roles: RoleCheck,
    resolvers: HashMap<&'static str, Arc<dyn Resolve>>,
    objects: Option<GrantRoutes>,
}

impl DecisionCheck {
    /// A checker reading `store` through `cache`, with the resolver of the kind `workspace` ([`WorkspacePath`]).
    /// Subscribe `cache` to the outbox ([`Cache::on_event`]) where it is made.
    #[must_use]
    pub fn new(store: Store, cache: Arc<Cache>) -> Self {
        let roles = RoleCheck::new(store.clone());
        let mut check = Self {
            store,
            cache,
            roles,
            resolvers: HashMap::new(),
            objects: None,
        };
        check.resolvers.insert("workspace", Arc::new(WorkspacePath));
        check
    }

    /// Decides routes of `resource_kind` through `resolver` from now on (replacing the one it had).
    #[must_use]
    pub fn with(mut self, resource_kind: &'static str, resolver: Arc<dyn Resolve>) -> Self {
        self.resolvers.insert(resource_kind, resolver);
        self
    }

    /// Names the refused object and its owner in the `403` of an object that access can be asked for
    /// (`details.access_request`, [`crate::access_requests`]), read through `objects`.
    #[must_use]
    pub fn with_requests(mut self, objects: GrantRoutes) -> Self {
        self.objects = Some(objects);
        self
    }

    /// The resolver and verb for a route the full decision takes, or `None` for one that goes to [`RoleCheck`].
    fn full(
        &self,
        verb: &str,
        resource_kind: &str,
        params: &[(String, String)],
    ) -> Option<(&Arc<dyn Resolve>, Verb, String)> {
        if resource_kind == "principal" {
            return None;
        }
        let (_, ws) = params.iter().find(|(name, _)| name == "ws")?;
        if resource_kind == BODY_OBJECT {
            let resolver = self.resolvers.get("workspace")?;
            return Some((resolver, Verb::Use, ws.clone()));
        }
        if verb == "create" {
            let kind = created_in_workspace(resource_kind)?;
            return Some((
                self.resolvers.get("workspace")?,
                Verb::Create(kind),
                ws.clone(),
            ));
        }
        let resolver = self.resolvers.get(resource_kind)?;
        Some((resolver, verb_of(verb)?, ws.clone()))
    }
}

/// What the full decision answers on one object.
enum Answer {
    /// No such object.
    Absent,
    /// The object is there and hidden from the caller: the same `404`, marked for the refusal's audit record.
    Hidden,
    /// Visible, and the verb is not held: the object, for the refusal's detail.
    Denied(Option<Node>),
    /// The principal is not active.
    Inactive,
    /// The verb is held.
    Allowed,
}

impl DecisionCheck {
    /// Decides `verb` on the object `resolver` finds, at the cost the module doc promises for an absent one.
    async fn decide(
        &self,
        caller: &Caller,
        resolver: &Arc<dyn Resolve>,
        verb: Verb,
        workspace: Uuid,
        resource_kind: &str,
        params: &[(String, String)],
    ) -> Result<Answer, ApiError> {
        let found = resolver
            .resolve(&self.store, caller.org_id, workspace, params)
            .await
            .map_err(|e| failure(&e))?;
        let absent = found.is_none();
        let path = found.unwrap_or_else(|| stand_in(workspace, resource_kind, params));
        let decisions = self
            .cache
            .decide_many(
                &self.store,
                caller.org_id,
                workspace,
                caller.principal_id,
                verb,
                &[path.as_slice()],
            )
            .await
            .map_err(|e| failure(&e))?;
        Ok(match decisions.first().map(|d| d.outcome) {
            _ if absent => Answer::Absent,
            Some(Outcome::Allowed) => Answer::Allowed,
            Some(Outcome::Denied) => Answer::Denied(path.last().cloned()),
            Some(Outcome::Inactive(_)) => Answer::Inactive,
            Some(Outcome::Hidden) => Answer::Hidden,
            None => Answer::Absent,
        })
    }
}

fn denied() -> ApiError {
    ApiError::new(
        ErrorCode::PermissionDenied,
        "You do not have the access this needs.",
    )
    .with_hint("Ask an admin of the workspace or the organization.")
}

impl AccessCheck for DecisionCheck {
    fn check<'a>(
        &'a self,
        caller: &'a Caller,
        verb: &'static str,
        resource_kind: &'static str,
        entry: &'static RouteEntry,
        params: &'a [(String, String)],
    ) -> CheckFuture<'a> {
        let full = if is_org_route(entry.path) {
            None
        } else {
            self.full(verb, resource_kind, params)
        };
        let Some((resolver, verb, ws)) = full else {
            return self.roles.check(caller, verb, resource_kind, entry, params);
        };
        Box::pin(async move {
            let workspace = ws
                .parse::<WorkspaceId>()
                .map(|ws| ws.as_uuid())
                .map_err(|_| ApiError::not_found())?;
            match self
                .decide(caller, resolver, verb, workspace, resource_kind, params)
                .await?
            {
                Answer::Allowed => Ok(()),
                Answer::Inactive => Err(denied()),
                Answer::Denied(node) => {
                    let detail = match (&self.objects, node) {
                        (Some(objects), Some(node)) => {
                            objects.request_detail(caller, workspace, &node).await?
                        }
                        _ => None,
                    };
                    Err(match detail {
                        Some(detail) => denied().with_facts(detail),
                        None => denied(),
                    })
                }
                Answer::Hidden => Err(ApiError::hidden()),
                Answer::Absent => Err(ApiError::not_found()),
            }
        })
    }
}

/// The same decision as [`AccessCheck::check`], as a handler's question: grants and teams count, and a hidden
/// object, a malformed id or no `ws` is `false`. What [`AccessCheck::check`] leaves to [`RoleCheck`] is asked there.
impl HoldsCheck for DecisionCheck {
    fn holds<'a>(
        &'a self,
        caller: &'a Caller,
        verb: &'static str,
        resource_kind: &'static str,
        params: &'a [(String, String)],
    ) -> HoldsFuture<'a> {
        // `object` stands for an object only the handler knows, and its gate answer is `use` on the workspace: as an
        // answer to a question about another verb it would be wrong.
        let full = if resource_kind == BODY_OBJECT {
            None
        } else {
            self.full(verb, resource_kind, params)
        };
        let Some((resolver, verb, ws)) = full else {
            return self.roles.holds(caller, verb, resource_kind, params);
        };
        Box::pin(async move {
            let Ok(workspace) = ws.parse::<WorkspaceId>() else {
                return Ok(false);
            };
            let answer = self
                .decide(
                    caller,
                    resolver,
                    verb,
                    workspace.as_uuid(),
                    resource_kind,
                    params,
                )
                .await?;
            Ok(matches!(answer, Answer::Allowed))
        })
    }
}
