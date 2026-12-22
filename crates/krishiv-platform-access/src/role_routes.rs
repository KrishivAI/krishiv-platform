// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The role-binding routes of [`crate::roles`] (section 6 rows 4 and 5): `GET` and `PUT
//! /api/v1/w/{ws}/role-bindings[/{principal}]` and `/api/v1/org/role-bindings[/{principal}]`. The route table
//! asks `MANAGE` on the workspace (a workspace admin, X1) or on the organization (an organization admin); the
//! handlers check the body and the principal.
//!
//! **A workspace's roles** (`role_bindings`): a `PUT` names every role the principal holds there after the call (`viewer`, `operator`, `admin`;
//! `org_admin` is `400` on `roles`). The principal is a person who is a member of the workspace, a team, a service principal or an agent of the
//! organization (`404` for an id that names none, `400` on `principal` for a person who is not a member) *(mine)*. **An agent's
//! roles are not set here**: its admission to the workspace makes it a viewer and its removal ends that, with its tokens and grants, so every
//! `PUT` that names one is `400 KRISHIV_AGENT_GRANT_NOT_ALLOWED` and a denied `role_binding.set` record. The call locks the workspace's `workspace_permission_versions` row first, so two writers of one workspace's roles
//! never both write from a stale read; a call that changes nothing writes nothing more. A change raises the workspace's permission version,
//! writes one `role_binding.set` record (details: the principal and its roles after the call) and one `role.changed` event (subject
//! `workspace_permissions`, its sequence the new permission version), on which rule 8's cache drops the workspace's decisions.
//!
//! **The organization admins** (`org_role_bindings`): a `PUT` with `["org_admin"]` or `[]`, for a person of the
//! organization that is not `deactivated` (`400` on `principal` otherwise). The call locks every `org_admin` row
//! first; removing the last active organization admin is `409 KRISHIV_LAST_ADMIN` and changes nothing. A new
//! admin who is `active` needs a credential that the organization's `sign_in.methods` accepts, or the `PUT` is `409`
//! [`ADMINS_WOULD_LOSE_ACCESS`] with `details.admins` naming them (section 6a rule 1a, [`ways_in`]) *(mine)*; a
//! `pending` person is let through, since accepting the invitation enrols what the setting asks for. A change
//! writes one `org_role_binding.set` organization record and one `role.changed` event with no workspace (subject
//! the principal, its sequence the principal's `event_seq` raised by one), on which the cache drops the
//! organization's decisions. No workspace permission version is raised (an organization transaction sees no
//! workspace row); the raised `event_seq` is in every cached decision's stamp of that principal ([`crate::cache`]),
//! so a replica that missed the event does not serve the `USE` an organization admin had *(mine)*.
//!
//! **The decision is made again under the locks** (`RoleRoutes::decided`): the route's gate read the caller's right in
//! a transaction of its own, so a right lost since would still write one change, and these routes make admins. A
//! workspace `PUT` decides `MANAGE` on the workspace as a grant change does (`GrantRoutes::manage_in`), an
//! organization `PUT` reads that the caller is still an active organization admin after the `org_admin` rows are
//! locked. A caller who is not any more gets `403`, which the access check in front of the route records, and nothing
//! changes.
//!
//! **A failed `PUT`**: one that was allowed and finds its principal and then fails leaves one `failed` record with the same
//! details ([`Attempt`]).
//!
//! **Lists** are by `(name, id)` of the principal, one item a principal with its roles.

use std::collections::BTreeSet;
use std::sync::Arc;

use axum::Extension;
use axum::extract::{Path, RawQuery};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use jiff::Timestamp;
use krishiv_platform_api::audited::{Attempt, Changed, Recorder};
use krishiv_platform_api::{
    ApiJson, ApiQuery, ApiRouter, Caller, HttpError, MountError, RouteEntry, page,
};
use krishiv_platform_store::outbox::{self, NewEvent};
use krishiv_platform_store::records::audit::{
    AuditRecord, Object, Outcome as RecordOutcome, Party, PrincipalKind as RecordKind, RecordTable,
    write_record,
};
use krishiv_platform_store::ways_in::{self, ADMINS_WOULD_LOSE_ACCESS};
use krishiv_platform_store::{Store, StoreError, TenantTx};
use krishiv_platform_types::clock::{Clock, SystemClock};
use krishiv_platform_types::{
    ApiError, ErrorCode, FieldProblem, Page, PageSize, PageToken, PersonId, PlatformId as _,
};
use serde::Deserialize;
use serde_json::Value;
use uuid::Uuid;

use crate::decide::failure;
use crate::decision::{Kind, Node, Outcome};
use crate::grant_read::principal_refs;
use crate::grant_routes::{
    AGENT_GRANT_NOT_ALLOWED, GrantRoutes, action, denial_minute, grantee_of, prefix_fits,
    principal_party, problem, signed_in, workspace_of, write_denied,
};
use crate::roles::{self, Role, RoleBinding, Roles};

/// The class of a `PUT` that would leave the organization with no active admin.
pub const LAST_ADMIN: &str = "KRISHIV_LAST_ADMIN";

/// The routes' state: the store.
#[derive(Debug, Clone)]
pub struct RoleRoutes {
    store: Store,
    clock: Arc<dyn Clock>,
}

/// `?page_size=&page_token=`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ListQuery {
    page_size: Option<u32>,
    page_token: Option<PageToken>,
}

/// Where a binding sits.
#[derive(Debug, Clone, Copy)]
enum Scope {
    Workspace(Uuid),
    Organization,
}

fn role_word(role: Role) -> &'static str {
    match role {
        Role::Viewer => "viewer",
        Role::Operator => "operator",
        Role::Admin => "admin",
        Role::OrgAdmin => "org_admin",
    }
}

fn role_of(word: &str) -> Result<Role, StoreError> {
    Ok(match word {
        "viewer" => Role::Viewer,
        "operator" => Role::Operator,
        "admin" => Role::Admin,
        "org_admin" => Role::OrgAdmin,
        other => return Err(StoreError::Schema(format!("a role: {other}"))),
    })
}

fn bad_token() -> ApiError {
    ApiError::invalid_fields(
        "The page token is not one this server wrote.",
        vec![FieldProblem {
            field: "page_token".to_owned(),
            problem: "is not valid".to_owned(),
        }],
    )
}

impl RoleRoutes {
    /// The routes over `store`.
    #[must_use]
    pub fn new(store: Store) -> Self {
        Self {
            store,
            clock: Arc::new(SystemClock),
        }
    }

    /// Counts denials in the minutes of `clock` ([`SystemClock`] by default; a test pins it).
    #[must_use]
    pub fn with_clock(mut self, clock: Arc<dyn Clock>) -> Self {
        self.clock = clock;
        self
    }

    async fn begin(&self, org: Uuid, scope: Scope) -> Result<TenantTx, ApiError> {
        match scope {
            Scope::Workspace(ws) => self.store.workspace(org, ws).await,
            Scope::Organization => self.store.organization(org).await,
        }
        .map_err(|e| failure(&e))
    }

    /// `GET …/role-bindings` of `scope`.
    async fn list(
        &self,
        caller: Caller,
        scope: Scope,
        raw: Option<&str>,
        query: ListQuery,
    ) -> Result<Response, ApiError> {
        let size = PageSize::new(query.page_size)?.get();
        let filters = page::filters_of(raw);
        let after = match &query.page_token {
            None => None,
            Some(token) => {
                let key = page::decode(token, &filters, jiff::Timestamp::now())?;
                let name = key.first().and_then(Value::as_str).map(str::to_owned);
                let id = key
                    .get(1)
                    .and_then(Value::as_str)
                    .and_then(|s| Uuid::parse_str(s).ok());
                match (name, id) {
                    (Some(name), Some(id)) => Some((name, id)),
                    _ => return Err(bad_token()),
                }
            }
        };
        let mut tx = self.begin(caller.org_id, scope).await?;
        let read = bindings_page(&mut tx, scope, after.as_ref(), size)
            .await
            .map_err(|e| failure(&e))?;
        let more = read.len() > usize::try_from(size).unwrap_or(usize::MAX);
        let read: Vec<_> = read
            .into_iter()
            .take(usize::try_from(size).unwrap_or(usize::MAX))
            .collect();
        let ids: BTreeSet<Uuid> = read.iter().map(|(id, _, _)| *id).collect();
        let refs = principal_refs(&mut tx, &ids)
            .await
            .map_err(|e| failure(&e))?;
        tx.commit().await.map_err(|e| failure(&e))?;
        let mut items = Vec::with_capacity(read.len());
        let mut last = None;
        for (id, name, words) in read {
            let principal = refs.get(&id).cloned().ok_or_else(|| {
                failure(&StoreError::Schema(
                    "a binding names no principal".to_owned(),
                ))
            })?;
            let roles = words
                .iter()
                .map(|w| role_of(w))
                .collect::<Result<BTreeSet<_>, _>>()
                .map_err(|e| failure(&e))?
                .into_iter()
                .collect();
            last = Some((name.clone(), id));
            items.push(RoleBinding {
                id: principal.id.clone(),
                principal,
                name,
                roles,
            });
        }
        let next_page_token = last.filter(|_| more).map(|(name, id)| {
            page::encode(
                vec![Value::String(name), Value::String(id.to_string())],
                &filters,
                jiff::Timestamp::now(),
            )
        });
        let answer = Page {
            items,
            next_page_token,
        };
        Ok((StatusCode::OK, axum::Json(answer)).into_response())
    }

    /// Takes the locks of a change in `scope` and decides again, in `tx`, that `caller` may make it (module doc):
    /// `None` when it may not any more. The organization's answer is its `org_admin` rows, now locked, with each
    /// principal's state; a workspace's is empty.
    async fn decided(
        tx: &mut TenantTx,
        caller: Caller,
        scope: Scope,
    ) -> Result<Option<Vec<(Uuid, String)>>, ApiError> {
        match scope {
            Scope::Workspace(ws) => {
                let nodes = [Node {
                    kind: Kind::Workspace,
                    id: ws.to_string(),
                    owner: None,
                }];
                let decided = GrantRoutes::manage_in(tx, caller, ws, &nodes).await?;
                Ok((decided == Outcome::Allowed).then(Vec::new))
            }
            Scope::Organization => {
                let admins: Vec<(Uuid, String)> = sqlx::query_as(
                    "SELECT b.principal_id, p.state FROM org_role_bindings b \
                     JOIN principals p ON p.org_id = b.org_id AND p.id = b.principal_id \
                     WHERE b.role = 'org_admin' ORDER BY b.principal_id FOR UPDATE OF b",
                )
                .fetch_all(&mut **tx)
                .await
                .map_err(|e| failure(&StoreError::from(e)))?;
                // A statement of its own: the one above read the states before it waited for the rows.
                let active: bool = sqlx::query_scalar(
                    "SELECT EXISTS (SELECT 1 FROM principals WHERE id = $1 AND state = 'active')",
                )
                .bind(caller.principal_id)
                .fetch_one(&mut **tx)
                .await
                .map_err(|e| failure(&StoreError::from(e)))?;
                let admin = admins.iter().any(|(id, _)| *id == caller.principal_id);
                Ok((active && admin).then_some(admins))
            }
        }
    }

    /// `PUT …/role-bindings/{principal}` of `scope`.
    async fn put(
        &self,
        caller: Caller,
        recorder: &Recorder,
        scope: Scope,
        principal: &str,
        body: Roles,
    ) -> Result<Response, ApiError> {
        let target = grantee_of(principal, "principal")?;
        let wanted: BTreeSet<Role> = body.roles.iter().copied().collect();
        let allowed: &[Role] = match scope {
            Scope::Workspace(_) => &[Role::Viewer, Role::Operator, Role::Admin],
            Scope::Organization => &[Role::OrgAdmin],
        };
        if wanted.iter().any(|r| !allowed.contains(r)) {
            return Err(ApiError::invalid_fields(
                "A role is not one of this scope.",
                vec![problem("roles", "not a role of this scope")],
            ));
        }
        let (entry, table) = match scope {
            Scope::Workspace(_) => (&roles::BINDING_PUT, RecordTable::Workspace),
            Scope::Organization => (&roles::ORG_BINDING_PUT, RecordTable::Organization),
        };
        let mut tx = self.begin(caller.org_id, scope).await?;
        let Some(admins) = Self::decided(&mut tx, caller, scope).await? else {
            // The access check in front of the route records this `403`, as it records its own.
            return Err(ApiError::new(
                ErrorCode::PermissionDenied,
                "You do not have the access this needs.",
            )
            .with_hint("Ask an admin of the workspace or the organization."));
        };
        let found: Option<(String, String)> =
            sqlx::query_as("SELECT kind, state FROM principals WHERE id = $1")
                .bind(target)
                .fetch_optional(&mut *tx)
                .await
                .map_err(|e| failure(&StoreError::from(e)))?;
        let Some((kind, state)) = found.filter(|(kind, _)| prefix_fits(principal, kind)) else {
            return Err(ApiError::not_found());
        };
        let party = principal_party(&mut tx, caller.principal_id).await?;
        let target_wire = if kind == "team" {
            principal.to_owned()
        } else {
            principal_party(&mut tx, target).await?.0
        };
        let record = Record {
            caller: &party,
            target: &target_wire,
            roles: &wanted,
            recorder,
            table,
            entry,
            minute: denial_minute(self.clock.as_ref()),
        };
        if matches!(scope, Scope::Workspace(_)) && kind == "agent" {
            record.write(&mut tx, Some(AGENT_GRANT_NOT_ALLOWED)).await?;
            tx.commit().await.map_err(|e| failure(&e))?;
            return Err(ApiError::new(
                ErrorCode::InvalidRequest,
                "An agent's roles are not set here: it is a viewer of each workspace it is admitted to.",
            )
            .with_class(AGENT_GRANT_NOT_ALLOWED, None)
            .with_hint(
                "Admit it with POST /api/v1/w/{ws}/agents, or remove it with DELETE /api/v1/w/{ws}/agents/{agent}.",
            ));
        }
        let mut attempt = Attempt::begin(tx).await.map_err(|e| e.0)?;
        let target = Target {
            id: target,
            kind: &kind,
            state: &state,
            admins: &admins,
        };
        let made = set_roles(attempt.tx(), caller, scope, &target, &wanted, &record).await;
        let words = record.words();
        let on = Changed {
            table,
            object: record.object(),
            changes: &[],
            details: &record.details(&words),
            compute_id: None,
        };
        attempt
            .end(recorder, entry, &on, made.map_err(HttpError))
            .await
            .map_err(|e| e.0)
    }
}

/// The principal a `PUT` sets the roles of.
struct Target<'a> {
    id: Uuid,
    kind: &'a str,
    state: &'a str,
    /// The organization's `org_admin` rows with each one's state, locked by `decided`; empty for a workspace.
    admins: &'a [(Uuid, String)],
}

/// Sets `target`'s roles in `scope` to `wanted` in `tx`, which holds the locks of `decided`, with `record` when they
/// change, and gives the route's answer. The caller commits.
async fn set_roles(
    tx: &mut TenantTx,
    caller: Caller,
    scope: Scope,
    target: &Target<'_>,
    wanted: &BTreeSet<Role>,
    record: &Record<'_>,
) -> Result<Response, ApiError> {
    let Target {
        id: target,
        kind,
        state,
        admins,
    } = *target;
    match scope {
        Scope::Workspace(ws) => {
            if kind == "person" {
                let member: bool = sqlx::query_scalar(
                        "SELECT EXISTS (SELECT 1 FROM workspace_members WHERE workspace_id = $1 AND principal_id = $2)",
                    )
                    .bind(ws)
                    .bind(target)
                    .fetch_one(&mut **tx)
                    .await
                    .map_err(|e| failure(&StoreError::from(e)))?;
                if !member {
                    return Err(ApiError::invalid_fields(
                        "The person is not a member of the workspace.",
                        vec![problem("principal", "not a member of the workspace")],
                    ));
                }
            }
        }
        Scope::Organization => {
            if kind != "person" || state == "deactivated" {
                return Err(not_a_person());
            }
            let is_admin = admins.iter().any(|(id, _)| *id == target);
            let others = admins
                .iter()
                .filter(|(id, s)| *id != target && s == "active")
                .count();
            if is_admin && wanted.is_empty() && others == 0 {
                return Err(ApiError::new(
                    ErrorCode::Conflict,
                    "The organization keeps at least one active admin.",
                )
                .with_class(LAST_ADMIN, None)
                .with_hint("Make another person an organization admin first."));
            }
            if !is_admin && !wanted.is_empty() {
                keeps_a_way_in(tx, caller.org_id, target).await?;
            }
        }
    }

    let held = held_roles(tx, scope, target)
        .await
        .map_err(|e| failure(&e))?;
    if held != *wanted {
        write_change(tx, scope, target, caller.principal_id, &held, wanted)
            .await
            .map_err(|e| failure(&e))?;
        record.write(tx, None).await?;
    }
    let ids = BTreeSet::from([target]);
    let refs = principal_refs(tx, &ids).await.map_err(|e| failure(&e))?;
    let principal = refs.get(&target).cloned().ok_or_else(ApiError::not_found)?;
    let answer = RoleBinding {
        id: principal.id.clone(),
        name: principal.name.clone().unwrap_or_default(),
        principal,
        roles: wanted.iter().copied().collect(),
    };
    Ok((StatusCode::OK, axum::Json(answer)).into_response())
}

/// The `400` of an organization role for a principal that cannot hold one.
fn not_a_person() -> ApiError {
    ApiError::invalid_fields(
        "Only a person of the organization who is not deactivated is an organization admin.",
        vec![problem("principal", "not an active or pending person")],
    )
}

/// Refuses to make `person` an organization admin when they are active and have no way to sign in under the
/// organization's `sign_in.methods` (module doc), with the locks of [`ways_in::lock_person`] held in `tx`.
async fn keeps_a_way_in(tx: &mut TenantTx, org_id: Uuid, person: Uuid) -> Result<(), ApiError> {
    let db = |e: sqlx::Error| failure(&StoreError::from(e));
    let state = ways_in::lock_person(tx, org_id, person).await.map_err(db)?;
    if state.is_none_or(|s| s == "deactivated") {
        return Err(not_a_person());
    }
    let methods = ways_in::methods(tx, org_id).await.map_err(db)?;
    let without = ways_in::without(tx, org_id, &methods, Some(person))
        .await
        .map_err(db)?;
    let Some((id, name)) = without.into_iter().next() else {
        return Ok(());
    };
    let mut facts = serde_json::Map::new();
    facts.insert(
        "admins".to_owned(),
        serde_json::json!([{ "id": PersonId::from_uuid(id).to_string(), "name": name }]),
    );
    Err(ApiError::new(
        ErrorCode::Conflict,
        "The person would be an organization admin with no way to sign in; `details.admins` names them.",
    )
    .with_class(ADMINS_WOULD_LOSE_ACCESS, None)
    .with_hint("Have them enrol a credential the sign-in setting accepts first.")
    .with_facts(facts))
}

/// One `(principal, name, roles)` a principal, `size + 1` at most, after `after`.
async fn bindings_page(
    tx: &mut TenantTx,
    scope: Scope,
    after: Option<&(String, Uuid)>,
    size: u32,
) -> Result<Vec<(Uuid, String, Vec<String>)>, StoreError> {
    let limit = i64::from(size) + 1;
    let rows = match scope {
        Scope::Workspace(ws) => {
            sqlx::query_as(
                "SELECT p.id, p.name, array_agg(b.role ORDER BY b.role) FROM role_bindings b \
                 JOIN principals p ON p.org_id = b.org_id AND p.id = b.principal_id \
                 WHERE b.workspace_id = $1 AND ($2::text IS NULL OR (p.name, p.id) > ($2::text, $3::uuid)) \
                 GROUP BY p.id, p.name ORDER BY p.name, p.id LIMIT $4",
            )
            .bind(ws)
            .bind(after.map(|a| a.0.as_str()))
            .bind(after.map(|a| a.1))
            .bind(limit)
            .fetch_all(&mut **tx)
            .await?
        }
        Scope::Organization => {
            sqlx::query_as(
                "SELECT p.id, p.name, array_agg(b.role ORDER BY b.role) FROM org_role_bindings b \
                 JOIN principals p ON p.org_id = b.org_id AND p.id = b.principal_id \
                 WHERE ($1::text IS NULL OR (p.name, p.id) > ($1::text, $2::uuid)) \
                 GROUP BY p.id, p.name ORDER BY p.name, p.id LIMIT $3",
            )
            .bind(after.map(|a| a.0.as_str()))
            .bind(after.map(|a| a.1))
            .bind(limit)
            .fetch_all(&mut **tx)
            .await?
        }
    };
    Ok(rows)
}

/// The roles `principal` holds in `scope` now.
async fn held_roles(
    tx: &mut TenantTx,
    scope: Scope,
    principal: Uuid,
) -> Result<BTreeSet<Role>, StoreError> {
    let words: Vec<String> = match scope {
        Scope::Workspace(ws) => {
            sqlx::query_scalar(
                "SELECT role FROM role_bindings WHERE workspace_id = $1 AND principal_id = $2",
            )
            .bind(ws)
            .bind(principal)
            .fetch_all(&mut **tx)
            .await?
        }
        Scope::Organization => {
            sqlx::query_scalar("SELECT role FROM org_role_bindings WHERE principal_id = $1")
                .bind(principal)
                .fetch_all(&mut **tx)
                .await?
        }
    };
    words.iter().map(|w| role_of(w)).collect()
}

/// Writes the difference of `held` and `wanted`, then the version and the event (module doc).
async fn write_change(
    tx: &mut TenantTx,
    scope: Scope,
    principal: Uuid,
    by: Uuid,
    held: &BTreeSet<Role>,
    wanted: &BTreeSet<Role>,
) -> Result<(), StoreError> {
    for role in held.difference(wanted) {
        let query = match scope {
            Scope::Workspace(ws) => sqlx::query(
                "DELETE FROM role_bindings WHERE workspace_id = $1 AND principal_id = $2 AND role = $3",
            )
            .bind(ws),
            Scope::Organization => sqlx::query(
                "DELETE FROM org_role_bindings WHERE principal_id = $1 AND role = $2",
            ),
        };
        query
            .bind(principal)
            .bind(role_word(*role))
            .execute(&mut **tx)
            .await?;
    }
    for role in wanted.difference(held) {
        match scope {
            Scope::Workspace(ws) => {
                sqlx::query(
                    "INSERT INTO role_bindings (org_id, workspace_id, principal_id, role, bound_by) \
                     VALUES (current_setting('krishiv.org_id')::uuid, $1, $2, $3, $4)",
                )
                .bind(ws)
                .bind(principal)
                .bind(role_word(*role))
                .bind(by)
                .execute(&mut **tx)
                .await?;
            }
            Scope::Organization => {
                sqlx::query(
                    "INSERT INTO org_role_bindings (org_id, principal_id, role, bound_by) \
                     VALUES (current_setting('krishiv.org_id')::uuid, $1, $2, $3)",
                )
                .bind(principal)
                .bind(role_word(*role))
                .bind(by)
                .execute(&mut **tx)
                .await?;
            }
        }
    }
    let roles: Vec<&str> = wanted.iter().map(|r| role_word(*r)).collect();
    let data = serde_json::json!({ "principal_id": principal.to_string(), "roles": roles });
    let actor = serde_json::json!({ "principal_id": by.to_string() }).to_string();
    let (workspace_id, subject_type, subject_id, seq) = match scope {
        Scope::Workspace(ws) => {
            let version: i64 = sqlx::query_scalar(
                "UPDATE workspace_permission_versions SET version = version + 1 \
                 WHERE workspace_id = $1 RETURNING version",
            )
            .bind(ws)
            .fetch_one(&mut **tx)
            .await?;
            (Some(ws), "workspace_permissions", ws, version)
        }
        Scope::Organization => {
            // The principal's own counter (`principals.event_seq`): every writer of its subject takes the row,
            // an outbox prune never sends it back, and a replica's cached decision of this principal stamped
            // with the older value is not served ([`crate::cache`]).
            let seq: i64 = sqlx::query_scalar(
                "UPDATE principals SET event_seq = event_seq + 1 WHERE id = $1 RETURNING event_seq",
            )
            .bind(principal)
            .fetch_one(&mut **tx)
            .await?;
            (None, "principal", principal, seq)
        }
    };
    outbox::append(
        tx,
        &NewEvent {
            id: Uuid::new_v4(),
            kind: "role.changed".to_owned(),
            workspace_id,
            subject_type: subject_type.to_owned(),
            subject_id,
            seq,
            actor,
            data: data.to_string(),
            schema: 1,
        },
    )
    .await
}

/// The record of a `PUT`.
struct Record<'a> {
    caller: &'a (String, RecordKind),
    target: &'a str,
    roles: &'a BTreeSet<Role>,
    recorder: &'a Recorder,
    table: RecordTable,
    entry: &'static RouteEntry,
    minute: Timestamp,
}

impl<'r> Record<'r> {
    /// The roles asked for, as the record's details name them.
    fn words(&self) -> String {
        let roles: Vec<&str> = self.roles.iter().map(|r| role_word(*r)).collect();
        roles.join(",")
    }

    fn details<'a>(&'a self, words: &'a str) -> [(&'a str, &'a str); 2] {
        [("principal_id", self.target), ("roles", words)]
    }

    const fn object(&self) -> Object<'r> {
        Object {
            kind: "principal",
            id: Some(self.target),
            name: None,
        }
    }

    async fn write(&self, tx: &mut TenantTx, denied: Option<&str>) -> Result<(), ApiError> {
        let words = self.words();
        let details = self.details(&words);
        let outcome = match denied {
            None => RecordOutcome::Allowed,
            Some(class) => RecordOutcome::Denied {
                chain: None,
                reason_class: Some(class),
            },
        };
        let mut record = AuditRecord::new(Uuid::new_v4(), self.table, action(self.entry), outcome);
        record.principal = Some(Party {
            id: &self.caller.0,
            name: None,
            kind: self.caller.1,
        });
        record.object = Some(self.object());
        record.details = &details;
        self.recorder.fill(&mut record);
        if denied.is_some() {
            return write_denied(tx, &record, self.minute).await;
        }
        write_record(tx, &record)
            .await
            .map(|_| ())
            .map_err(|e| failure(&e))
    }
}

/// Mounts the four entries of [`roles`] on `router`, answered from `routes`.
///
/// # Errors
/// [`MountError`] as [`ApiRouter::mount`].
pub fn mount_roles<S>(router: ApiRouter<S>, routes: &RoleRoutes) -> Result<ApiRouter<S>, MountError>
where
    S: Clone + Send + Sync + 'static,
{
    let (a, b, c, d) = (
        routes.clone(),
        routes.clone(),
        routes.clone(),
        routes.clone(),
    );
    router
        .mount(
            &roles::BINDINGS,
            move |caller: Option<Extension<Caller>>,
                  Path(ws): Path<String>,
                  RawQuery(raw): RawQuery,
                  ApiQuery(query): ApiQuery<ListQuery>| async move {
                let caller = signed_in(caller)?;
                let scope = Scope::Workspace(workspace_of(&ws).map_err(HttpError)?);
                a.list(caller, scope, raw.as_deref(), query)
                    .await
                    .map_err(HttpError)
            },
        )?
        .mount(
            &roles::BINDING_PUT,
            move |caller: Option<Extension<Caller>>,
                  recorder: Recorder,
                  Path((ws, principal)): Path<(String, String)>,
                  ApiJson(body): ApiJson<Roles>| async move {
                let caller = signed_in(caller)?;
                let scope = Scope::Workspace(workspace_of(&ws).map_err(HttpError)?);
                b.put(caller, &recorder, scope, &principal, body)
                    .await
                    .map_err(HttpError)
            },
        )?
        .mount(
            &roles::ORG_BINDINGS,
            move |caller: Option<Extension<Caller>>,
                  RawQuery(raw): RawQuery,
                  ApiQuery(query): ApiQuery<ListQuery>| async move {
                let caller = signed_in(caller)?;
                c.list(caller, Scope::Organization, raw.as_deref(), query)
                    .await
                    .map_err(HttpError)
            },
        )?
        .mount(
            &roles::ORG_BINDING_PUT,
            move |caller: Option<Extension<Caller>>,
                  recorder: Recorder,
                  Path(principal): Path<String>,
                  ApiJson(body): ApiJson<Roles>| async move {
                let caller = signed_in(caller)?;
                d.put(caller, &recorder, Scope::Organization, &principal, body)
                    .await
                    .map_err(HttpError)
            },
        )
}
