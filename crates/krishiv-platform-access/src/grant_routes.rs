// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The handlers of a workspace's grants (section 6a rows "`GET …/grants?object=`" and "One writer"): `GET`
//! ([`grants::GRANTS`]), `POST` ([`grants::GRANT_ADD`]) and `DELETE` ([`grants::GRANT_REMOVE`]) of
//! `/api/v1/w/{ws}/grants`, over [`crate::grant_read::object_grants`] and [`write::grant_write`].
//!
//! **The object is the body's (or the query's).** The route table names the kind `object` for a write, which
//! the frame's gate cannot resolve (it sees no body): [`crate::check::DecisionCheck`] decides it as `use` on the
//! workspace, and the handler then decides `MANAGE` on the named object itself, never from rule 8's cache (a
//! `MANAGE`-level action is never served from it). `<kind>/<id>` is resolved by the [`ObjectPath`] registered for
//! the kind ([`GrantRoutes::with`]); the kind `workspace` is built in, and a module owning another kind
//! (catalog, computes, jobs) registers its own where `platformd` composes it. A kind with no resolver, or an
//! object the resolver does not find, is `404`, as is an object the caller cannot see (hidden means absent). An
//! object the resolver does not find is decided too, on a stand-in path of its own ([`crate::check::stand_in`]),
//! before its `404`, so the answer's time does not tell an absent object from a hidden one.
//!
//! **A write**, in one transaction under the workspace: the workspace's permission lock
//! ([`crate::read::lock_permissions`]) and share locks on the caller's own principal and team member rows
//! ([`crate::read::lock_principal`], so an organization role revoke, a state change or a team removal of the caller
//! cannot commit between the decision and the write), the decision read in that transaction, then
//! [`write::grant_write`] with one audit record per changed row (`grant.create` / `grant.delete`, the caller as
//! principal, the request's support id). A refusal the handler decides writes one denied record of the route's
//! action in a transaction of its own: `MANAGE` missing (`403`) and rule 8's agent refusal (`400`
//! [`AGENT_GRANT_NOT_ALLOWED`]; a missing `MANAGE` is recorded as `permission_denied`). Every denied record of this
//! crate's routes goes through `write_denied`, which counts it first. A write that was allowed and then fails (no
//! such grantee) leaves one `failed` record with the grantee and the verbs ([`Attempt`]). `POST` answers the
//! object's grants after the change (`200`), `DELETE` `204`.
//!
//! **The body** ([`GrantChange`]): `verbs` are the wire words (`USE`, `READ`, `WRITE`, `RUN`, `RUN CODE`,
//! `CREATE`, `MANAGE`); `kind` is required with `CREATE` and refused without it; each verb must be one the object's
//! kind takes ([`grantable`]), and a new `CREATE` one of a kind created there ([`created_in`]);
//! `grantee` is a person, team or service principal id of the organization.

use std::collections::{BTreeSet, HashMap};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use jiff::Timestamp;
use krishiv_platform_types::clock::{Clock, SystemClock};

use axum::Extension;
use axum::extract::Path;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use krishiv_platform_api::audited::{Attempt, Changed, Recorder};
use krishiv_platform_api::{
    ApiJson, ApiQuery, ApiRouter, Audit, Caller, HttpError, MountError, RouteEntry,
};
use krishiv_platform_store::records::audit::{
    AuditRecord, Object, Outcome as RecordOutcome, Party, PrincipalKind as RecordKind, RecordTable,
    write_record,
};
use krishiv_platform_store::records::denials::{Denial, Verdict, count_denial};
use krishiv_platform_store::{Store, StoreError, TenantTx};
use krishiv_platform_types::{
    ApiError, ErrorCode, FieldProblem, HiddenObject, PersonId, PlatformId, ServicePrincipalId,
    TeamId, WorkspaceId,
};
use serde::Deserialize;
use uuid::Uuid;

use crate::check::{stand_in, workspace_node};
use crate::decide::failure;
use crate::decision::{Kind, Node, Outcome, Role, Verb};
use crate::grant_read::{Named, Viewer, object_grants, teams_of};
use crate::grants::{self, GrantChange};
use crate::read::{decide_many, decide_many_in, lock_permissions, lock_principal, read_in};
use crate::write::{self, Add, End, Entry, GrantOutcome, GrantWrite, WriteError};

/// The class of `400` when an add would give an agent `MANAGE`, `WRITE`, `CREATE` or a secret's `READ`
/// (its error table).
pub const AGENT_GRANT_NOT_ALLOWED: &str = "KRISHIV_AGENT_GRANT_NOT_ALLOWED";

/// The class of `400` when an add would give `MANAGE` an end: its holder could grant themself a right without one.
pub const GRANT_EXPIRY_ON_MANAGE: &str = "KRISHIV_GRANT_EXPIRY_ON_MANAGE";

/// The future an [`ObjectPath`] answers with: the object's path, or `None` when there is no such object.
pub type PathFuture<'a> =
    Pin<Box<dyn Future<Output = Result<Option<Vec<Named>>, StoreError>> + Send + 'a>>;

/// Names an object of one kind, by its wire id or its name, as a path from its workspace down. An id is read first; a
/// text that is none is a name, and names a live object only. What a route stores is the id of the path's end.
pub trait ObjectPath: Send + Sync + 'static {
    /// Refuses an `id` that no object of this kind can have, with the reason, before it is looked up.
    ///
    /// # Errors
    ///
    /// The refusal. The default takes every id: one that names nothing is absent.
    fn check_id(&self, _id: &str) -> Result<(), ApiError> {
        Ok(())
    }

    /// Whether `id` is a wire id of this kind; any other text is a name. A call that gives a name is answered and
    /// recorded the same whether the name is taken by an object hidden from the caller or by none. The default is for
    /// a kind without names.
    fn is_id(&self, _id: &str) -> bool {
        true
    }

    /// The path of the object `id` (its wire id or its name, the part after `<kind>/`) in `workspace` of `org`, owners
    /// included; `path[0]` is the workspace. `None` when there is no such object.
    ///
    /// # Errors
    /// The store read's.
    fn path<'a>(
        &'a self,
        store: &'a Store,
        org: Uuid,
        workspace: Uuid,
        id: &'a str,
    ) -> PathFuture<'a>;

    /// The object `id` as [`ObjectPath::path`] answers it, and one in its module's trash too: `DELETE …/grants`
    /// reads its object here, because a grant on an object in the trash can still be revoked (`catalog.md`
    /// section 10). The same reads either way, so a live, a dropped and an absent object cost the same. A kind without a
    /// trash keeps this default.
    ///
    /// # Errors
    /// The store read's.
    fn removable<'a>(
        &'a self,
        store: &'a Store,
        org: Uuid,
        workspace: Uuid,
        id: &'a str,
    ) -> RemovableFuture<'a> {
        Box::pin(async move {
            let path = self.path(store, org, workspace, id).await?;
            Ok(path.map(|path| Removable {
                path,
                dropped: None,
            }))
        })
    }

    /// The path and name of each of `ids` (node ids of this kind in `workspace` of `org`, as `grants.object_id`
    /// holds them, not wire ids), in `ids`' order:
    /// `None` for one that is not an object. `GET …/shared` reads a round's candidates of a kind through one call,
    /// so a resolver reads them in one statement (`api.md` section 1a's statement count).
    ///
    /// # Errors
    /// The store read's.
    fn listed<'a>(
        &'a self,
        store: &'a Store,
        org: Uuid,
        workspace: Uuid,
        ids: &'a [String],
    ) -> ListedFuture<'a>;
}

/// An object a grant can be removed from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Removable {
    /// The path, `path[0]` the workspace, as [`ObjectPath::path`] answers it.
    pub path: Vec<Named>,
    /// Set for an object in the trash.
    pub dropped: Option<Dropped>,
}

/// The drop of an object in the trash.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Dropped {
    /// Who dropped it, when that is known.
    pub by: Option<Uuid>,
}

/// The future an [`ObjectPath::removable`] answers with.
pub type RemovableFuture<'a> =
    Pin<Box<dyn Future<Output = Result<Option<Removable>, StoreError>> + Send + 'a>>;

/// An object as a list names it: its path from the workspace down and its name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listed {
    /// The path, `path[0]` the workspace, as [`ObjectPath::path`] answers it.
    pub path: Vec<Named>,
    /// The object's name.
    pub name: String,
}

/// The future an [`ObjectPath::listed`] answers with.
pub type ListedFuture<'a> =
    Pin<Box<dyn Future<Output = Result<Vec<Option<Listed>>, StoreError>> + Send + 'a>>;

/// The kind `workspace`: only the route's own workspace, by its `ws_…` id.
#[derive(Debug, Clone, Copy, Default)]
pub struct WorkspaceObject;

impl ObjectPath for WorkspaceObject {
    fn path<'a>(
        &'a self,
        _store: &'a Store,
        _org: Uuid,
        workspace: Uuid,
        id: &'a str,
    ) -> PathFuture<'a> {
        Box::pin(async move {
            let named = id.parse::<WorkspaceId>().ok().map(|w| w.as_uuid());
            Ok((named == Some(workspace)).then(|| vec![workspace_named(workspace)]))
        })
    }

    fn listed<'a>(
        &'a self,
        store: &'a Store,
        org: Uuid,
        workspace: Uuid,
        ids: &'a [String],
    ) -> ListedFuture<'a> {
        Box::pin(async move {
            let own = |id: &String| Uuid::parse_str(id).ok() == Some(workspace);
            if !ids.iter().any(own) {
                return Ok(vec![None; ids.len()]);
            }
            let mut tx = store.workspace(org, workspace).await?;
            let name: Option<String> = sqlx::query_scalar(
                "SELECT name FROM workspaces WHERE id = $1 AND deleted_at IS NULL",
            )
            .bind(workspace)
            .fetch_optional(&mut *tx)
            .await?;
            tx.commit().await?;
            Ok(ids
                .iter()
                .map(|id| {
                    let name = name.clone().filter(|_| own(id))?;
                    Some(Listed {
                        path: vec![workspace_named(workspace)],
                        name,
                    })
                })
                .collect())
        })
    }
}

/// The workspace's node with its wire id, the first of every path.
#[must_use]
pub fn workspace_named(workspace: Uuid) -> Named {
    Named {
        node: workspace_node(workspace),
        wire: WorkspaceId::from_uuid(workspace).to_string(),
    }
}

/// The routes' state: the store and the resolver of each kind.
#[derive(Clone)]
pub struct GrantRoutes {
    store: Store,
    objects: HashMap<Kind, Arc<dyn ObjectPath>>,
    clock: Arc<dyn Clock>,
}

impl std::fmt::Debug for GrantRoutes {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GrantRoutes")
            .field("kinds", &self.objects.keys().collect::<Vec<_>>())
            .finish_non_exhaustive()
    }
}

impl GrantRoutes {
    /// The routes over `store`, with the resolver of the kind `workspace` ([`WorkspaceObject`]).
    #[must_use]
    pub fn new(store: Store) -> Self {
        let mut objects: HashMap<Kind, Arc<dyn ObjectPath>> = HashMap::new();
        objects.insert(Kind::Workspace, Arc::new(WorkspaceObject));
        Self {
            store,
            objects,
            clock: Arc::new(SystemClock),
        }
    }

    /// Counts denials in the minutes of `clock` ([`SystemClock`] by default; a test pins it).
    #[must_use]
    pub fn with_clock(mut self, clock: Arc<dyn Clock>) -> Self {
        self.clock = clock;
        self
    }

    /// Resolves objects of `kind` through `resolver` from now on (replacing the one it had).
    #[must_use]
    pub fn with(mut self, kind: Kind, resolver: Arc<dyn ObjectPath>) -> Self {
        self.objects.insert(kind, resolver);
        self
    }

    /// The resolver of `kind`, if one is registered.
    pub(crate) fn resolver(&self, kind: Kind) -> Option<&Arc<dyn ObjectPath>> {
        self.objects.get(&kind)
    }

    /// The store the routes read.
    pub(crate) fn store(&self) -> &Store {
        &self.store
    }

    /// The path of `object` (`<kind>/<id>`); `None` when no such object is in the workspace (the route still
    /// decides, on [`Self::nodes`]' stand-in, before it answers `404`). `404` at once for a kind with no resolver.
    pub(crate) async fn resolve(
        &self,
        org: Uuid,
        workspace: Uuid,
        object: &str,
    ) -> Result<Option<Vec<Named>>, ApiError> {
        let (kind, id) = parse_object(object)?;
        let resolver = self.objects.get(&kind).ok_or_else(ApiError::not_found)?;
        resolver.check_id(id)?;
        Ok(resolver
            .path(&self.store, org, workspace, id)
            .await
            .map_err(|e| failure(&e))?
            .filter(|p| {
                p.first()
                    .is_some_and(|n| n.node == workspace_node(workspace))
            }))
    }

    /// As [`Self::resolve`], an object in the trash included ([`ObjectPath::removable`]).
    async fn resolve_removable(
        &self,
        org: Uuid,
        workspace: Uuid,
        object: &str,
    ) -> Result<Option<Removable>, ApiError> {
        let (kind, id) = parse_object(object)?;
        let resolver = self.objects.get(&kind).ok_or_else(ApiError::not_found)?;
        resolver.check_id(id)?;
        Ok(resolver
            .removable(&self.store, org, workspace, id)
            .await
            .map_err(|e| failure(&e))?
            .filter(|r| {
                r.path
                    .first()
                    .is_some_and(|n| n.node == workspace_node(workspace))
            }))
    }

    /// The `404` of `object` (`<kind>/<id or name>`) for a call that needs `privilege` on it: it is hidden from the
    /// caller and has the wire id `hidden`, or (`None`) there is no such object. By a name the two are one refusal
    /// ([`ApiError::unseen_name`]); by an id only the hidden one is a refusal, and its record names it.
    pub(crate) fn unseen(
        &self,
        object: &str,
        hidden: Option<&str>,
        privilege: &'static str,
    ) -> ApiError {
        let Ok((kind, id)) = parse_object(object) else {
            return ApiError::not_found();
        };
        let by_name = self
            .objects
            .get(&kind)
            .is_some_and(|resolver| !resolver.is_id(id));
        match hidden {
            _ if by_name => ApiError::unseen_name(kind.word(), privilege),
            Some(wire_id) => hidden_from(kind, wire_id, privilege),
            None => ApiError::not_found(),
        }
    }

    /// The nodes a decision on `object` takes: its path's, or for an absent one ([`Self::resolve`]'s `None`)
    /// [`stand_in`]'s, so an absent object costs a decision of its own as a hidden one does (section 8, "response
    /// time does not tell the two apart").
    pub(crate) fn nodes(workspace: Uuid, object: &str, found: Option<&[Named]>) -> Vec<Node> {
        match found {
            Some(path) => path.iter().map(|n| n.node.clone()).collect(),
            None => {
                let (kind, id) = object.split_once('/').unwrap_or((object, ""));
                stand_in(workspace, kind, &[("object".to_owned(), id.to_owned())])
            }
        }
    }

    /// The caller's `MANAGE` decision on `nodes`, read now (never the cache), in its own transaction: for a route
    /// that only reads on it.
    pub(crate) async fn manage(
        &self,
        caller: Caller,
        workspace: Uuid,
        nodes: &[Node],
    ) -> Result<Outcome, ApiError> {
        let decided = decide_many(
            &self.store,
            caller.org_id,
            workspace,
            caller.principal_id,
            Verb::Manage,
            &[nodes],
        )
        .await
        .map_err(|e| failure(&e))?;
        Ok(decided.first().map_or(Outcome::Hidden, |d| d.outcome))
    }

    /// The caller's `MANAGE` decision on `nodes` in `tx`, after the workspace's permission lock
    /// ([`lock_permissions`]) and the caller's row locks ([`lock_principal`]): a route that writes on the decision
    /// writes in `tx` too, so a revoke of the caller's right cannot commit between the two.
    ///
    /// The locks are taken *before* the decision, so any workspace member, manager or not, holds the workspace's
    /// permission row lock for the length of its request. That is on purpose: a caller refused `MANAGE` does the
    /// same work as one allowed, and a hidden object the same as an absent one (hidden means absent). Only a
    /// `DELETE` on a securable in the trash reads the grants once more ([`Self::manage_dropped_in`]). Do not move the
    /// locks after the decision.
    pub(crate) async fn manage_in(
        tx: &mut TenantTx,
        caller: Caller,
        workspace: Uuid,
        nodes: &[Node],
    ) -> Result<Outcome, ApiError> {
        lock_permissions(tx, workspace)
            .await
            .map_err(|e| failure(&e))?;
        lock_principal(tx, caller.principal_id)
            .await
            .map_err(|e| failure(&e))?;
        Self::manage_unlocked_in(tx, caller, workspace, nodes).await
    }

    /// The decision of [`Self::manage_in`] without its locks: only for a route that writes nothing on it.
    pub(crate) async fn manage_unlocked_in(
        tx: &mut TenantTx,
        caller: Caller,
        workspace: Uuid,
        nodes: &[Node],
    ) -> Result<Outcome, ApiError> {
        let decided = decide_many_in(tx, workspace, caller.principal_id, Verb::Manage, &[nodes])
            .await
            .map_err(|e| failure(&e))?;
        Ok(decided.first().map_or(Outcome::Hidden, |d| d.outcome))
    }

    /// Whether the caller may remove a grant from the object in the trash at the end of `nodes`, after the locks of
    /// [`Self::manage_in`] in `tx`: [`Outcome::Allowed`] for a caller who sees it there (`catalog.md` section 10:
    /// an admin of the workspace, its owner unless that is an agent, which manages nothing (rule 8), or the one who dropped it and still manages it), else
    /// [`Outcome::Hidden`], never a refusal that would tell the object is in the trash. The organization admin role
    /// alone is no workspace admin here, as at the trash's own routes.
    async fn manage_dropped_in(
        tx: &mut TenantTx,
        caller: Caller,
        workspace: Uuid,
        nodes: &[Node],
        dropped: Dropped,
    ) -> Result<Outcome, ApiError> {
        let mut read = read_in(tx, workspace, caller.principal_id, &[nodes])
            .await
            .map_err(|e| failure(&e))?;
        read.subject.org_admin = false;
        let root = [workspace_node(workspace)];
        let on = |path: &[Node], verb| read.decide(workspace, path, verb).outcome;
        if !matches!(on(&root, Verb::Use), Outcome::Allowed | Outcome::Denied) {
            return Ok(Outcome::Hidden);
        }
        let admin = read.subject.roles.iter().any(|(r, _)| *r == Role::Admin)
            && on(&root, Verb::Manage) == Outcome::Allowed;
        let owner =
            !read.subject.agent && nodes.last().and_then(|n| n.owner) == Some(caller.principal_id);
        let dropper =
            dropped.by == Some(caller.principal_id) && on(nodes, Verb::Manage) == Outcome::Allowed;
        Ok(if admin || owner || dropper {
            Outcome::Allowed
        } else {
            Outcome::Hidden
        })
    }

    pub(crate) async fn begin(
        &self,
        caller: Caller,
        workspace: Uuid,
    ) -> Result<TenantTx, ApiError> {
        self.store
            .workspace(caller.org_id, workspace)
            .await
            .map_err(|e| failure(&e))
    }

    /// `GET …/grants?object=&grantee=`.
    async fn list(
        &self,
        caller: Caller,
        ws: &str,
        query: GrantsQuery,
    ) -> Result<Response, ApiError> {
        let workspace = workspace_of(ws)?;
        let grantee = query
            .grantee
            .as_deref()
            .map(|g| grantee_of(g, "grantee"))
            .transpose()?;
        let found = self
            .resolve(caller.org_id, workspace, &query.object)
            .await?;
        let nodes = Self::nodes(workspace, &query.object, found.as_deref());
        let decided = self.manage(caller, workspace, &nodes).await?;
        let Some(path) = found else {
            return Err(ApiError::not_found());
        };
        let manage = match decided {
            Outcome::Allowed => true,
            Outcome::Denied => false,
            Outcome::Hidden | Outcome::Inactive(_) => return Err(ApiError::not_found()),
        };
        let mut tx = self.begin(caller, workspace).await?;
        let mut own: BTreeSet<Uuid> = teams_of(&mut tx, caller.principal_id)
            .await
            .map_err(|e| failure(&e))?
            .into_iter()
            .collect();
        own.insert(caller.principal_id);
        let answer = object_grants(
            &self.store,
            &mut tx,
            caller.org_id,
            workspace,
            &path,
            &Viewer { manage, own },
            grantee,
        )
        .await
        .map_err(|e| failure(&e))?;
        tx.commit().await.map_err(|e| failure(&e))?;
        Ok((StatusCode::OK, axum::Json(answer)).into_response())
    }

    /// `POST` (`add`) or `DELETE` of `…/grants`.
    async fn change(
        &self,
        caller: Caller,
        recorder: &Recorder,
        ws: &str,
        body: GrantChange,
        entry: &'static RouteEntry,
    ) -> Result<Response, ApiError> {
        let add = std::ptr::eq(entry, &grants::GRANT_ADD);
        let workspace = workspace_of(ws)?;
        let (kind, id) = parse_object(&body.object)?;
        let verbs = verbs_of(kind, &body, add)?;
        if kind == Kind::Tag
            && id.contains('=')
            && let Some(i) = verbs.iter().position(|v| *v != Verb::Read)
        {
            return Err(ApiError::invalid_fields(
                "The verbs are not ones this object takes.",
                vec![problem(
                    &format!("verbs[{i}]"),
                    "one value of a tag takes READ only",
                )],
            ));
        }
        let end = end_of(add, &body)?;
        let grantee = grantee_of(&body.grantee, "grantee")?;
        let (found, dropped) = if add {
            let found = self.resolve(caller.org_id, workspace, &body.object).await?;
            (found, None)
        } else {
            self.resolve_removable(caller.org_id, workspace, &body.object)
                .await?
                .map_or((None, None), |r| (Some(r.path), r.dropped))
        };
        let nodes = Self::nodes(workspace, &body.object, found.as_deref());
        let mut tx = self.begin(caller, workspace).await?;
        let mut decided = Self::manage_in(&mut tx, caller, workspace, &nodes).await?;
        if let Some(dropped) = dropped {
            decided = Self::manage_dropped_in(&mut tx, caller, workspace, &nodes, dropped).await?;
        }
        let Some(object) = found.as_deref().and_then(<[Named]>::last) else {
            return Err(self.unseen(&body.object, None, "MANAGE"));
        };
        // The object's own id, not the body's spelling of it.
        let wire_id = object.wire.as_str();
        let refusal = Refusal {
            caller,
            recorder,
            workspace,
            entry,
            kind,
            wire_id,
        };
        match decided {
            Outcome::Allowed => {}
            Outcome::Hidden => {
                return Err(self.unseen(&body.object, Some(wire_id), "MANAGE"));
            }
            Outcome::Denied | Outcome::Inactive(_) => {
                drop(tx);
                self.refused(&refusal, None).await?;
                return Err(ApiError::new(
                    ErrorCode::PermissionDenied,
                    "You do not have the access this needs.",
                )
                .with_hint("Ask someone who manages the object to share it."));
            }
        }

        let call = Change {
            caller,
            recorder,
            workspace,
            entry,
            kind,
            object,
            path: found.as_deref().unwrap_or_default(),
            verbs: &verbs,
            grantee,
            grantee_wire: &body.grantee,
            end,
        };
        let mut attempt = Attempt::begin(tx).await.map_err(|e| e.0)?;
        let made = self.write_change(attempt.tx(), &call).await;
        if let Err(error) = &made
            && error.class() == Some(AGENT_GRANT_NOT_ALLOWED)
        {
            drop(attempt);
            self.refused(&refusal, Some(AGENT_GRANT_NOT_ALLOWED))
                .await?;
            return made;
        }
        let words: BTreeSet<&str> = verbs.iter().map(|v| v.columns().0).collect();
        let words: Vec<&str> = words.into_iter().collect();
        let on = Changed {
            table: RecordTable::Workspace,
            object: Object {
                kind: kind.word(),
                id: Some(wire_id),
                name: None,
            },
            changes: &[],
            details: &[
                ("grantee_id", &grantee.to_string()),
                ("verbs", &words.join(",")),
            ],
            compute_id: None,
        };
        attempt
            .end(recorder, entry, &on, made.map_err(HttpError))
            .await
            .map_err(|e| e.0)
    }

    /// Makes the allowed `call` in `tx`, with a record per changed row, and gives the route's answer. The caller
    /// commits.
    async fn write_change(
        &self,
        tx: &mut TenantTx,
        call: &Change<'_>,
    ) -> Result<Response, ApiError> {
        grantee_in(tx, call.grantee_wire, "grantee").await?;
        let add = std::ptr::eq(call.entry, &grants::GRANT_ADD);
        let grantee = call.grantee;
        let entries: Vec<Entry> = call
            .verbs
            .iter()
            .map(|&verb| Entry { verb, grantee })
            .collect();
        let (adds, removes): (Vec<Add>, Vec<Entry>) = if add {
            let adds = entries.into_iter().map(|entry| Add {
                entry,
                end: call.end,
            });
            (adds.collect(), Vec::new())
        } else {
            (Vec::new(), entries)
        };
        let principal = principal_party(tx, call.caller.principal_id).await?;
        let mut record = AuditRecord::new(
            Uuid::nil(),
            RecordTable::Workspace,
            action(call.entry),
            RecordOutcome::Allowed,
        );
        record.principal = Some(Party {
            id: &principal.0,
            name: None,
            kind: principal.1,
        });
        call.recorder.fill(&mut record);
        let actor =
            serde_json::json!({ "principal_id": call.caller.principal_id.to_string() }).to_string();
        let written = write::grant_write(
            tx,
            &GrantWrite {
                org: call.caller.org_id,
                workspace: call.workspace,
                kind: call.kind,
                object_id: &call.object.node.id,
                object_wire: &call.object.wire,
                adds: &adds,
                removes: &removes,
                granted_by: call.caller.principal_id,
                if_match: None,
                record,
                actor: &actor,
            },
        )
        .await
        .map_err(|error| match error {
            WriteError::Agent { .. } => ApiError::new(
                ErrorCode::InvalidRequest,
                "An agent is never granted MANAGE, WRITE, CREATE or a secret's READ.",
            )
            .with_class(AGENT_GRANT_NOT_ALLOWED, None),
            WriteError::NoGrantee(_) => ApiError::invalid_fields(
                "The grantee is not a principal of the organization.",
                vec![problem("grantee", "no such principal")],
            ),
            WriteError::Both(_) => unkeyed("a row is both added and removed"),
            WriteError::EndOnManage(_) => ApiError::invalid_fields(
                "A MANAGE grant has no end.",
                vec![problem("expires_at", "not with MANAGE")],
            )
            .with_class(GRANT_EXPIRY_ON_MANAGE, None)
            .with_hint("Grant the verbs the work needs, with an end, and leave MANAGE out."),
            WriteError::PastEnd(_) => ApiError::invalid_fields(
                BAD_END,
                vec![problem("expires_at", "is not in the future")],
            ),
            WriteError::InTrash { .. } | WriteError::Gone { .. } => ApiError::not_found(),
            WriteError::Store(e) => failure(&e),
        })?;
        // Only a call with an `If-Match` is stale, and this one has none.
        if let GrantOutcome::Stale { .. } = written {
            return Err(unkeyed(
                "the object's grants version changed during the write",
            ));
        }
        if !add {
            return Ok(StatusCode::NO_CONTENT.into_response());
        }
        let mut own: BTreeSet<Uuid> = teams_of(tx, call.caller.principal_id)
            .await
            .map_err(|e| failure(&e))?
            .into_iter()
            .collect();
        own.insert(call.caller.principal_id);
        let answer = object_grants(
            &self.store,
            tx,
            call.caller.org_id,
            call.workspace,
            call.path,
            &Viewer { manage: true, own },
            None,
        )
        .await
        .map_err(|e| failure(&e))?;
        Ok((StatusCode::OK, axum::Json(answer)).into_response())
    }

    /// Writes the denied record of a refused write, in a transaction of its own.
    pub(crate) async fn refused(
        &self,
        refusal: &Refusal<'_>,
        class: Option<&str>,
    ) -> Result<(), ApiError> {
        let mut tx = self.begin(refusal.caller, refusal.workspace).await?;
        let principal = principal_party(&mut tx, refusal.caller.principal_id).await?;
        let mut record = AuditRecord::new(
            Uuid::new_v4(),
            RecordTable::Workspace,
            action(refusal.entry),
            RecordOutcome::Denied {
                chain: None,
                reason_class: Some(class.unwrap_or(ErrorCode::PermissionDenied.as_str())),
            },
        );
        record.principal = Some(Party {
            id: &principal.0,
            name: None,
            kind: principal.1,
        });
        record.object = Some(Object {
            kind: refusal.kind.word(),
            id: Some(refusal.wire_id),
            name: None,
        });
        record.privilege = Some("MANAGE");
        refusal.recorder.fill(&mut record);
        write_denied(&mut tx, &record, denial_minute(self.clock.as_ref())).await?;
        tx.commit().await.map_err(|e| failure(&e))
    }
}

/// The minute a denial is counted in: the start of `clock`'s current minute (`count_denial` takes the caller's
/// clock, not the database's).
pub(crate) fn denial_minute(clock: &dyn Clock) -> Timestamp {
    let now = clock.now();
    Timestamp::from_second(now.as_second() - now.as_second().rem_euclid(60)).unwrap_or(now)
}

/// Counts the denial `record` stands for in `tx` and writes the record unless a cap stopped it. The key is the
/// record's principal, action, object and reason (`permission_denied` when it names none); a workspace record
/// is counted as [`Denial::Data`], an organization record as [`Denial::OrgData`]. The caller commits: the
/// count and the record are one transaction (section 5.1 rule 1).
///
/// # Errors
/// `500` for a denied record with no principal or object (it would have no key), else as [`failure`].
pub(crate) async fn write_denied(
    tx: &mut TenantTx,
    record: &AuditRecord<'_>,
    minute: Timestamp,
) -> Result<(), ApiError> {
    let reason = match record.outcome {
        RecordOutcome::Denied { reason_class, .. } => {
            reason_class.unwrap_or(ErrorCode::PermissionDenied.as_str())
        }
        RecordOutcome::Allowed | RecordOutcome::Failed { .. } => {
            return Err(unkeyed("the record is not a denial"));
        }
    };
    let (Some(principal), Some(object_id)) =
        (record.principal.as_ref(), record.object.and_then(|o| o.id))
    else {
        return Err(unkeyed("the denied record names no principal or object"));
    };
    let denial = match record.table {
        RecordTable::Workspace => Denial::Data {
            principal_id: principal.id,
            action: record.action,
            object_id,
            reason_class: reason,
        },
        RecordTable::Organization => Denial::OrgData {
            principal_id: principal.id,
            action: record.action,
            object_id,
            reason_class: reason,
        },
    };
    if count_denial(tx, &denial, minute, record.id)
        .await
        .map_err(|e| failure(&e))?
        == Verdict::CountOnly
    {
        return Ok(());
    }
    write_record(tx, record).await.map_err(|e| failure(&e))?;
    Ok(())
}

/// The `404` of the object `wire_id` that its caller may not see, for a call that needed `privilege`; the access check
/// records it.
pub(crate) fn hidden_from(kind: Kind, wire_id: &str, privilege: &'static str) -> ApiError {
    ApiError::hidden_object(HiddenObject {
        kind: kind.word(),
        id: Some(wire_id.to_owned()),
        privilege,
    })
}

pub(crate) fn unkeyed(cause: &'static str) -> ApiError {
    ApiError::new(
        ErrorCode::Internal,
        "This did not finish. Try again. If it keeps happening, send the support id to your admin.",
    )
    .with_cause(cause)
}

/// A grant change its caller may make.
struct Change<'a> {
    caller: Caller,
    recorder: &'a Recorder,
    workspace: Uuid,
    entry: &'static RouteEntry,
    kind: Kind,
    object: &'a Named,
    path: &'a [Named],
    verbs: &'a [Verb],
    grantee: Uuid,
    /// The grantee as the body names it.
    grantee_wire: &'a str,
    /// The end the body gives the rows; a removal has none.
    end: End,
}

/// What a refused write's record names.
pub(crate) struct Refusal<'a> {
    pub(crate) caller: Caller,
    pub(crate) recorder: &'a Recorder,
    pub(crate) workspace: Uuid,
    pub(crate) entry: &'static RouteEntry,
    pub(crate) kind: Kind,
    pub(crate) wire_id: &'a str,
}

/// `?object=&grantee=`.
#[derive(Debug, Deserialize)]
struct GrantsQuery {
    object: String,
    #[serde(default)]
    grantee: Option<String>,
}

pub(crate) fn action(entry: &'static RouteEntry) -> &'static str {
    match entry.audit {
        Audit::Action(action) | Audit::AuditedRead(action) => action,
        Audit::ReadNotRecorded => "",
    }
}

pub(crate) fn problem(field: &str, problem: &str) -> FieldProblem {
    FieldProblem {
        field: field.to_owned(),
        problem: problem.to_owned(),
    }
}

pub(crate) fn workspace_of(ws: &str) -> Result<Uuid, ApiError> {
    ws.parse::<WorkspaceId>()
        .map(|w| w.as_uuid())
        .map_err(|_| ApiError::not_found())
}

/// `<kind>/<id>`: a known kind word and a non-empty id.
pub(crate) fn parse_object(object: &str) -> Result<(Kind, &str), ApiError> {
    object
        .split_once('/')
        .and_then(|(kind, id)| {
            Kind::from_word(kind)
                .filter(|_| !id.is_empty())
                .map(|k| (k, id))
        })
        .ok_or_else(|| {
            ApiError::invalid_fields(
                "The object is not `<kind>/<id or name>`.",
                vec![problem("object", "not <kind>/<id or name> of a known kind")],
            )
        })
}

/// A person, team or service principal id (an agent's is a service principal's).
pub(crate) fn grantee_of(id: &str, field: &str) -> Result<Uuid, ApiError> {
    id.parse::<PersonId>()
        .map(|p| p.as_uuid())
        .or_else(|_| id.parse::<TeamId>().map(|t| t.as_uuid()))
        .or_else(|_| id.parse::<ServicePrincipalId>().map(|s| s.as_uuid()))
        .map_err(|_| {
            ApiError::invalid_fields(
                "The grantee is not a principal's id.",
                vec![problem(field, "not a person, team or service principal id")],
            )
        })
}

/// Whether the wire id `id` (as [`grantee_of`] parsed it) is of a prefix that names a principal of the stored
/// `kind` (`principals.kind`): a person's id names a `person`, a team's a `team`, a service principal's a `service`
/// or an `agent` (nit: a team's uuid sent with a person's prefix is no such principal).
pub(crate) fn prefix_fits(id: &str, kind: &str) -> bool {
    if id.parse::<PersonId>().is_ok() {
        kind == "person"
    } else if id.parse::<TeamId>().is_ok() {
        kind == "team"
    } else {
        id.parse::<ServicePrincipalId>().is_ok() && matches!(kind, "service" | "agent")
    }
}

/// [`grantee_of`] in `tx`, refused the same way when the id's prefix does not fit the principal's kind
/// ([`prefix_fits`]); an id that names no principal passes, for the caller's own "no such principal" answer.
///
/// # Errors
/// `400` on `field` for an id that is no principal's or of the wrong prefix; a store failure.
pub(crate) async fn grantee_in(tx: &mut TenantTx, id: &str, field: &str) -> Result<Uuid, ApiError> {
    let grantee = grantee_of(id, field)?;
    let kind: Option<String> = sqlx::query_scalar("SELECT kind FROM principals WHERE id = $1")
        .bind(grantee)
        .fetch_optional(&mut **tx)
        .await
        .map_err(|e| failure(&StoreError::from(e)))?;
    match kind {
        Some(kind) if !prefix_fits(id, &kind) => Err(ApiError::invalid_fields(
            "The grantee is not a principal of the organization.",
            vec![problem(field, "no such principal")],
        )),
        _ => Ok(grantee),
    }
}

/// Whether an object of `kind` takes a grant of `verb` *(mine)*: the verbs that flow to it ([`Kind::takes`],
/// access model section 4a, and `MANAGE`), `RUN CODE` on the workspace only, `CREATE` on the containers (workspace,
/// catalog, schema) and `CREATE <foreign catalog>` on a connection, and `READ` where it reads other objects and nothing
/// of the object itself: on a tag, what carries it; on a catalog or a schema, all that lies in it, now and later. Not
/// on the workspace, where a role says that.
#[must_use]
pub const fn grantable(kind: Kind, verb: Verb) -> bool {
    match verb {
        Verb::RunCode => matches!(kind, Kind::Workspace),
        Verb::Create(created) => {
            matches!(
                kind,
                Kind::Workspace | Kind::Catalog | Kind::Schema | Kind::StorageCredential
            ) || matches!((kind, created), (Kind::Connection, Kind::ForeignCatalog))
        }
        Verb::Read => {
            matches!(
                kind,
                Kind::Tag | Kind::Catalog | Kind::ForeignCatalog | Kind::Schema
            ) || kind.takes(verb)
        }
        _ => kind.takes(verb),
    }
}

/// Whether `CREATE <created>` on an object of `kind` gives a right: each kind is created in the one container it lies
/// in (access model section 4a), and the right does not flow to the containers below.
#[must_use]
pub const fn created_in(created: Kind, kind: Kind) -> bool {
    match created {
        Kind::Schema => matches!(kind, Kind::Catalog),
        Kind::Table
        | Kind::View
        | Kind::MetricView
        | Kind::MaterializedView
        | Kind::StreamingTable
        | Kind::Volume
        | Kind::Function
        | Kind::Secret => matches!(kind, Kind::Schema),
        Kind::Catalog
        | Kind::Connection
        | Kind::StorageCredential
        | Kind::Compute
        | Kind::Job
        | Kind::Pipeline
        | Kind::Deployment
        | Kind::Alert
        | Kind::App
        | Kind::Project
        | Kind::Branch
        | Kind::SavedQuery
        | Kind::Dashboard
        | Kind::Tag => matches!(kind, Kind::Workspace),
        // A foreign catalog is registered on the connection it reads.
        Kind::ForeignCatalog => matches!(kind, Kind::Connection),
        // A location is made with a right on the credential that reaches it.
        Kind::ExternalLocation => matches!(kind, Kind::StorageCredential),
        // A workspace is in nothing, and a folder of a volume is made by writing a file, not by a `CREATE`.
        Kind::Workspace | Kind::VolumePath => false,
    }
}

/// The end the body asks for (`expires_at`): an add's only, an RFC 3339 time with an offset. Whether it is in the
/// future is the database's clock's answer ([`WriteError::PastEnd`]).
fn end_of(add: bool, body: &GrantChange) -> Result<End, ApiError> {
    let bad = |what: &str| ApiError::invalid_fields(BAD_END, vec![problem("expires_at", what)]);
    match &body.expires_at {
        None => Ok(End::Keep),
        Some(_) if !add => Err(bad("only when a grant is added")),
        Some(None) => Ok(End::Never),
        Some(Some(at)) => at
            .parse::<Timestamp>()
            .map(End::At)
            .map_err(|_| bad("is not an RFC 3339 time with an offset")),
    }
}

/// The message of `400` on `expires_at`.
const BAD_END: &str = "The end is not one this grant takes.";

/// The body's verbs as the decision names them (module doc). A new grant of `CREATE` must be one that gives a right
/// ([`created_in`]); a removal takes every kind a container took before that rule, so no old row is kept for ever.
fn verbs_of(kind: Kind, body: &GrantChange, add: bool) -> Result<Vec<Verb>, ApiError> {
    let bad = |field: &str, what: &str| {
        Err(ApiError::invalid_fields(
            "The verbs are not ones this object takes.",
            vec![problem(field, what)],
        ))
    };
    if body.verbs.is_empty() {
        return bad("verbs", "at least one verb");
    }
    let created = match body.kind.as_deref() {
        Some(word) => match Kind::from_word(word) {
            Some(k) => Some(k),
            None => return bad("kind", "not a known object kind"),
        },
        None => None,
    };
    let mut verbs = Vec::with_capacity(body.verbs.len());
    for (i, word) in body.verbs.iter().enumerate() {
        let field = format!("verbs[{i}]");
        let verb = if word == "CREATE" {
            match created {
                Some(k) => Verb::Create(k),
                None => return bad("kind", "required with CREATE"),
            }
        } else {
            match Verb::from_columns(word, "") {
                Some(v) => v,
                None => return bad(&field, "not a verb"),
            }
        };
        if !grantable(kind, verb) {
            return bad(&field, "not a verb this object's kind takes");
        }
        if let Verb::Create(created) = verb
            && add
            && !created_in(created, kind)
        {
            return bad("kind", "not created in an object of this kind");
        }
        verbs.push(verb);
    }
    if created.is_some() && !verbs.iter().any(|v| matches!(v, Verb::Create(_))) {
        return bad("kind", "only with CREATE");
    }
    Ok(verbs)
}

/// The caller's wire id and record kind (`principals.kind`; a principal with no row is recorded as a person).
///
/// # Errors
/// [`ErrorCode::Internal`] when the row cannot be read.
pub async fn principal_party(
    tx: &mut TenantTx,
    principal: Uuid,
) -> Result<(String, RecordKind), ApiError> {
    let kind: Option<String> = sqlx::query_scalar("SELECT kind FROM principals WHERE id = $1")
        .bind(principal)
        .fetch_optional(&mut **tx)
        .await
        .map_err(|e| failure(&StoreError::from(e)))?;
    Ok(match kind.as_deref() {
        Some("service") => (
            ServicePrincipalId::from_uuid(principal).to_string(),
            RecordKind::Service,
        ),
        Some("agent") => (
            ServicePrincipalId::from_uuid(principal).to_string(),
            RecordKind::Agent,
        ),
        _ => (
            PersonId::from_uuid(principal).to_string(),
            RecordKind::Person,
        ),
    })
}

pub(crate) fn signed_in(caller: Option<Extension<Caller>>) -> Result<Caller, HttpError> {
    caller.map(|Extension(c)| c).ok_or_else(|| {
        HttpError(ApiError::new(
            ErrorCode::Unauthenticated,
            "Sign in to continue.",
        ))
    })
}

/// Mounts [`grants::GRANTS`], [`grants::GRANT_ADD`] and [`grants::GRANT_REMOVE`] on `router`, answered from
/// `routes`. The router needs the access check ([`crate::check::DecisionCheck`]).
///
/// # Errors
/// [`MountError`] as [`ApiRouter::mount`].
pub fn mount_grants<S>(
    router: ApiRouter<S>,
    routes: &GrantRoutes,
) -> Result<ApiRouter<S>, MountError>
where
    S: Clone + Send + Sync + 'static,
{
    let (list, add, remove) = (routes.clone(), routes.clone(), routes.clone());
    router
        .mount(
            &grants::GRANTS,
            move |caller: Option<Extension<Caller>>,
                  Path(ws): Path<String>,
                  ApiQuery(query): ApiQuery<GrantsQuery>| async move {
                let caller = signed_in(caller)?;
                list.list(caller, &ws, query).await.map_err(HttpError)
            },
        )?
        .mount(
            &grants::GRANT_ADD,
            move |caller: Option<Extension<Caller>>,
                  recorder: Recorder,
                  Path(ws): Path<String>,
                  ApiJson(body): ApiJson<GrantChange>| async move {
                let caller = signed_in(caller)?;
                add.change(caller, &recorder, &ws, body, &grants::GRANT_ADD)
                    .await
                    .map_err(HttpError)
            },
        )?
        .mount(
            &grants::GRANT_REMOVE,
            move |caller: Option<Extension<Caller>>,
                  recorder: Recorder,
                  Path(ws): Path<String>,
                  ApiJson(body): ApiJson<GrantChange>| async move {
                let caller = signed_in(caller)?;
                remove
                    .change(caller, &recorder, &ws, body, &grants::GRANT_REMOVE)
                    .await
                    .map_err(HttpError)
            },
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    use krishiv_platform_types::log::Cause;

    #[test]
    fn a_call_without_a_caller_is_told_to_sign_in() {
        let refused = signed_in(None).err().map(|HttpError(e)| e);
        assert_eq!(
            refused.as_ref().map(|e| (e.code(), e.message())),
            Some((ErrorCode::Unauthenticated, "Sign in to continue."))
        );
    }

    #[test]
    fn a_failure_says_what_to_do_and_keeps_its_cause() {
        let error = unkeyed("no key");
        assert_eq!(error.code(), ErrorCode::Internal);
        assert_eq!(
            error.message(),
            "This did not finish. Try again. If it keeps happening, send the support id to your admin."
        );
        assert_eq!(error.cause().map(Cause::as_str), Some("no key"));
    }
}
