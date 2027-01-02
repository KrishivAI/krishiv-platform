// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The minimal access decision of `platformd serve` (queue row ID1-6a, 4 and 5): roles only, no grants, no
//! chain, no cache. ID1-6's `decide` (grants, ownership, `access explain`, the 5-second cache) replaces
//! it.
//!
//! **What it reads**, in one statement under the caller's organization (and the route's workspace, when the path
//! names one): the principal's state, its organization admin role (`org_role_bindings`), and in the workspace its
//! membership (`workspace_members`: its own, or an active team's it is in) and roles (`role_bindings`: its own, and
//! those of the active teams it is in). Of an agent only its own `viewer` counts: no row makes it an operator or an
//! admin, and it has no role through a team.
//!
//! **The rule**, in order:
//! 1. A principal that is not `active` is denied, whatever it holds (section 4 rule 4, its first step).
//! 2. `use` on `principal` is the caller's own (the `/me/` routes take the principal from the caller, never the
//!    path): allowed. No other verb on a principal is decided here.
//! 3. A route under `/api/v1/org/` is the organization's: `use` on `organization` for every principal of it (the
//!    organization's name, the list of workspaces, which the handler narrows), anything else for an organization
//!    admin (section 4 rule 2: "what every `/api/v1/org/` route asks for"). The admin gets `404` for a
//!    `/org/workspaces/{ws}` that is none of the organization's workspaces; a deleted one still in its grace
//!    period is let through, the handler answering by its state (`tenancy.md` section 7: `GET` by id and
//!    `:restore` are the admin's). An `/org/workspaces/{ws}` entry asking a verb on the `workspace` kind (`GET`
//!    asks `use`, the rename `manage`) is also the workspace's own: a caller who is not the organization admin is
//!    decided as on a workspace route (rule 4), so a member reads its workspace and a workspace admin renames it,
//!    and a stranger gets `404`. A route asking `manage` on a `team` (`{team}`: its members) or a
//!    `service_principal` (`{service_principal}`: its tokens) is also allowed to a holder of `MANAGE` on that
//!    object: an `org_grants` row naming the caller or an active team it is in (section 6, the `org_grants` row). An
//!    agent never holds it (rule 8's use-time half; the grant-time half refuses the row), and an id that does not
//!    parse names nothing.
//! 4. A route that names a workspace (`{ws}`): a workspace that is not one of the organization's live ones is
//!    `404`. The organization admin has `manage` on its `workspace` and `object` kinds (members, role bindings,
//!    settings, grants: managing the workspace, section 4 rule 2), `use` on its `audit` kind (who did what there,
//!    which is no data) and no data right (rule 2: "gives no data right"); anything else goes by the caller's
//!    workspace roles: `admin` holds every verb (`MANAGE` covers the rest; `run_code` is granted by name, access
//!    model section 6, so never by a role), `operator` `use`, `run` and the `create` of a catalog, a compute and a
//!    job, `viewer` `use` and `run` on a `compute`, a member with no role `use`. A caller who is neither
//!    a member nor holds a role nor is the organization admin gets `404` (hidden means absent, rule 5); one who
//!    sees the workspace but lacks the verb gets `403`.
//!    **Which roles count** is the full decision's rule, so this gate is never wider than it: a person's own only
//!    while it is itself a member of the workspace, a team's for everyone in the team (who needs no membership of
//!    their own), an agent's only `viewer` and none of a team's. A team that is a member and holds no role makes
//!    everyone in it but an agent a member with no role. A deactivated team gives nothing.
//! 5. Anything else is refused.
//!
//! A bearer token's scope and workspace limit are applied by the frame's gate before this check
//! ([`krishiv_platform_api::TokenCap`]), so the token never gets more than its holder's roles allow, nor more than
//! its cap.

use krishiv_platform_api::access::{AccessCheck, CheckFuture, HoldsCheck, HoldsFuture};
use krishiv_platform_api::{Caller, RouteEntry};
use krishiv_platform_store::{Store, StoreError};
use krishiv_platform_types::{
    ApiError, ErrorCode, PlatformId, ServicePrincipalId, TeamId, WorkspaceId,
};
use uuid::Uuid;

/// The organization's own route (`GET` / `PATCH /api/v1/org`).
const ORG_ROOT: &str = "/api/v1/org";

/// The prefix of the routes under the organization's.
const ORG_ROUTES: &str = "/api/v1/org/";

/// Whether `path` is an organization route: `/api/v1/org` itself or one under it. The bare path has no
/// trailing `/`, so a prefix test alone would send it to "anything else is refused" (`403` for the admin too).
pub(crate) fn is_org_route(path: &str) -> bool {
    path == ORG_ROOT || path.starts_with(ORG_ROUTES)
}

/// A role in one workspace (`role_bindings.role`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WsRole {
    Viewer,
    Operator,
    Admin,
}

/// What the decision reads about the caller.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Facts {
    /// The principal exists and is `active`.
    active: bool,
    /// It holds `org_admin`.
    org_admin: bool,
    /// The workspace the path names is one of the organization's, deleted or not (`false` when none is named).
    exists: bool,
    /// It is also live (not deleted).
    live: bool,
    /// It is a member of that workspace, itself or through an active team.
    member: bool,
    /// Its roles there.
    roles: Vec<WsRole>,
    /// It holds `MANAGE` on the organization object the path names (an `org_grants` row of it or of a team it is
    /// in), and it is not an agent.
    org_manage: bool,
}

/// Where the route is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Place {
    /// Under `/api/v1/org/`; `true` when the path also names a workspace (`/org/workspaces/{ws}`).
    Organization(bool),
    /// It names a workspace.
    Workspace,
    /// Neither.
    Other,
}

/// What the decision answers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Outcome {
    Allowed,
    /// `403`.
    Denied,
    /// `404`: the caller may not see the workspace.
    Hidden,
}

/// What a principal is to a workspace now, for work done on its behalf with no request (a webhook's owner).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Standing {
    /// Deactivated, unknown, or no longer in the workspace (or the workspace is deleted).
    Gone,
    /// In the workspace without an admin role: what it may see of an object needs that object's grants.
    Member,
    /// The workspace's admin or an organization admin of a live workspace.
    Admin,
}

/// The minimal checker: organization admin and workspace roles, read from the store on each request.
#[derive(Debug, Clone)]
pub struct RoleCheck {
    store: Store,
}

impl RoleCheck {
    /// A checker reading `store`.
    #[must_use]
    pub fn new(store: Store) -> Self {
        Self { store }
    }

    /// Whether the caller is an active principal holding the `admin` role in `workspace_id`, a live workspace of
    /// its organization: the one role that holds every data verb without grants (rule 4). The Iceberg gate's
    /// minimal decision until ID1-6's grants exist; read from the store on each call.
    ///
    /// # Errors
    ///
    /// A store failure.
    pub async fn workspace_admin(
        &self,
        caller: &Caller,
        workspace_id: Uuid,
    ) -> Result<bool, StoreError> {
        let facts = self.facts(caller, Some(workspace_id), None).await?;
        Ok(is_workspace_admin(&facts))
    }

    /// The caller's [`Standing`] in `workspace_id`, read from the store on each call.
    ///
    /// # Errors
    ///
    /// A store failure.
    pub async fn standing(
        &self,
        caller: &Caller,
        workspace_id: Uuid,
    ) -> Result<Standing, StoreError> {
        let facts = self.facts(caller, Some(workspace_id), None).await?;
        Ok(standing(&facts))
    }

    /// Whether the caller is an active principal that belongs to `workspace_id`, a live workspace: a member of it, itself
    /// or through an active team, or the holder of a role there. An organization admin is asked like anyone else: to
    /// manage a workspace is not to be in it ([`Standing::Admin`] does not tell the two apart).
    ///
    /// # Errors
    ///
    /// A store failure.
    pub async fn belongs(&self, caller: &Caller, workspace_id: Uuid) -> Result<bool, StoreError> {
        let facts = self.facts(caller, Some(workspace_id), None).await?;
        Ok(belongs(&facts))
    }

    async fn facts(
        &self,
        caller: &Caller,
        workspace: Option<Uuid>,
        org_object: Option<(&'static str, Uuid)>,
    ) -> Result<Facts, StoreError> {
        let mut tx = match workspace {
            Some(ws) => self.store.workspace(caller.org_id, ws).await?,
            None => self.store.organization(caller.org_id).await?,
        };
        let row: (bool, bool, bool, bool, bool, Vec<String>, bool) = sqlx::query_as(
            "SELECT \
               coalesce((SELECT state = 'active' FROM principals WHERE id = $1), false), \
               coalesce((SELECT kind <> 'agent' FROM principals WHERE id = $1), false) \
                 AND EXISTS (SELECT 1 FROM org_role_bindings WHERE principal_id = $1 AND role = 'org_admin'), \
               EXISTS (SELECT 1 FROM workspaces WHERE id = $2), \
               EXISTS (SELECT 1 FROM workspaces WHERE id = $2 AND deleted_at IS NULL), \
               EXISTS (SELECT 1 FROM workspace_memberships_of($2, $1)), \
               coalesce((SELECT array_agg(DISTINCT b.role ORDER BY b.role) FROM role_bindings b \
                         JOIN principals p ON p.org_id = b.org_id AND p.id = $1 \
                         WHERE b.workspace_id = $2 AND ( \
                           (b.principal_id = $1 \
                             AND (p.kind <> 'agent' OR b.role = 'viewer') \
                             AND (p.kind <> 'person' OR EXISTS (SELECT 1 FROM workspace_memberships_of($2, $1) \
                               WHERE member_id = $1))) \
                           OR b.principal_id IN (SELECT team_id FROM active_teams_of($1)))), '{}'), \
               coalesce((SELECT kind <> 'agent' FROM principals WHERE id = $1), false) \
                 AND EXISTS (SELECT 1 FROM org_grants WHERE object_type = $3 AND object_id = $4 \
                   AND verb = 'MANAGE' AND kind = '' AND (grantee_id = $1 OR grantee_id IN \
                     (SELECT team_id FROM active_teams_of($1))))",
        )
        .bind(caller.principal_id)
        .bind(workspace)
        .bind(org_object.map(|(kind, _)| kind))
        .bind(org_object.map(|(_, id)| id.to_string()))
        .fetch_one(&mut *tx)
        .await
        .map_err(StoreError::Database)?;
        tx.commit().await?;
        let (active, org_admin, exists, live, member, roles, org_manage) = row;
        Ok(Facts {
            active,
            org_admin,
            exists,
            live,
            member,
            roles: roles
                .iter()
                .filter_map(|r| match r.as_str() {
                    "viewer" => Some(WsRole::Viewer),
                    "operator" => Some(WsRole::Operator),
                    "admin" => Some(WsRole::Admin),
                    _ => None,
                })
                .collect(),
            org_manage,
        })
    }
}

/// The organization object a `team` or `service_principal` route names (`org_grants.object_type` and the id),
/// when its parameter parses.
fn org_object(resource_kind: &str, params: &[(String, String)]) -> Option<(&'static str, Uuid)> {
    let param = |name: &str| {
        params
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.as_str())
    };
    match resource_kind {
        "team" => param("team")?
            .parse::<TeamId>()
            .ok()
            .map(|t| ("team", t.as_uuid())),
        "service_principal" => param("service_principal")?
            .parse::<ServicePrincipalId>()
            .ok()
            .map(|s| ("service_principal", s.as_uuid())),
        _ => None,
    }
}

impl AccessCheck for RoleCheck {
    fn check<'a>(
        &'a self,
        caller: &'a Caller,
        verb: &'static str,
        resource_kind: &'static str,
        entry: &'static RouteEntry,
        params: &'a [(String, String)],
    ) -> CheckFuture<'a> {
        Box::pin(async move {
            let named = params.iter().find(|(name, _)| name == "ws");
            let workspace = match named {
                Some((_, text)) => Some(
                    text.parse::<WorkspaceId>()
                        .map(|ws| ws.as_uuid())
                        .map_err(|_| ApiError::not_found())?,
                ),
                None => None,
            };
            let place = if is_org_route(entry.path) {
                Place::Organization(workspace.is_some())
            } else if workspace.is_some() {
                Place::Workspace
            } else {
                Place::Other
            };
            let facts = self
                .facts(caller, workspace, org_object(resource_kind, params))
                .await
                .map_err(|e| failure(&e))?;
            match rule(&facts, place, verb, resource_kind) {
                Outcome::Allowed => Ok(()),
                // A workspace that is not there, or no longer, hides nothing.
                Outcome::Hidden if facts.live => Err(ApiError::hidden()),
                Outcome::Hidden => Err(ApiError::not_found()),
                Outcome::Denied => Err(ApiError::new(
                    ErrorCode::PermissionDenied,
                    "You do not have the access this needs.",
                )
                .with_hint("Ask an admin of the workspace or the organization.")),
            }
        })
    }
}

/// The same rule as [`AccessCheck::check`] over a workspace: whether the caller holds `verb` on `resource_kind`
/// in the workspace `params` names. No audit record, no denial; a hidden workspace, a malformed id or no `ws` is
/// `false`.
impl HoldsCheck for RoleCheck {
    fn holds<'a>(
        &'a self,
        caller: &'a Caller,
        verb: &'static str,
        resource_kind: &'static str,
        params: &'a [(String, String)],
    ) -> HoldsFuture<'a> {
        Box::pin(async move {
            let Some(workspace) = params
                .iter()
                .find(|(name, _)| name == "ws")
                .and_then(|(_, text)| text.parse::<WorkspaceId>().ok())
            else {
                return Ok(false);
            };
            let facts = self
                .facts(caller, Some(workspace.as_uuid()), None)
                .await
                .map_err(|e| failure(&e))?;
            Ok(rule(&facts, Place::Workspace, verb, resource_kind) == Outcome::Allowed)
        })
    }
}

/// [`RoleCheck::workspace_admin`] over what was read.
fn is_workspace_admin(facts: &Facts) -> bool {
    facts.active && facts.live && facts.roles.contains(&WsRole::Admin)
}

/// [`RoleCheck::belongs`] over what was read.
fn belongs(facts: &Facts) -> bool {
    facts.active && facts.live && (facts.member || !facts.roles.is_empty())
}

fn standing(facts: &Facts) -> Standing {
    if !facts.active || !facts.live {
        Standing::Gone
    } else if facts.org_admin || is_workspace_admin(facts) {
        Standing::Admin
    } else if belongs(facts) {
        Standing::Member
    } else {
        Standing::Gone
    }
}

/// The decision over what was read (the module doc's rule).
fn rule(facts: &Facts, place: Place, verb: &str, kind: &str) -> Outcome {
    if !facts.active {
        return Outcome::Denied;
    }
    if kind == "principal" {
        return if verb == "use" {
            Outcome::Allowed
        } else {
            Outcome::Denied
        };
    }
    match place {
        Place::Organization(names_workspace) => {
            if facts.org_admin {
                if names_workspace && !facts.exists {
                    // `/org/workspaces/{ws}` for none of the organization's workspaces.
                    Outcome::Hidden
                } else {
                    Outcome::Allowed
                }
            } else if (verb == "use" && kind == "organization")
                || (verb == "manage"
                    && matches!(kind, "team" | "service_principal")
                    && facts.org_manage)
            {
                Outcome::Allowed
            } else if names_workspace && kind == "workspace" {
                in_workspace(facts, verb, kind)
            } else {
                Outcome::Denied
            }
        }
        Place::Workspace => in_workspace(facts, verb, kind),
        Place::Other => Outcome::Denied,
    }
}

/// The decision on a workspace the path names (rule 4).
fn in_workspace(facts: &Facts, verb: &str, kind: &str) -> Outcome {
    if !facts.live {
        return Outcome::Hidden;
    }
    let by_role = facts.roles.iter().any(|role| role_holds(*role, verb, kind))
        || (facts.member && verb == "use");
    let as_org_admin = facts.org_admin
        && match verb {
            "manage" => matches!(kind, "workspace" | "object"),
            "use" => kind == "audit",
            _ => false,
        };
    if by_role || as_org_admin {
        Outcome::Allowed
    } else if facts.member || !facts.roles.is_empty() || facts.org_admin {
        Outcome::Denied
    } else {
        Outcome::Hidden
    }
}

/// Whether `role` holds `verb` on an object of `kind` in its workspace (access model section 5).
fn role_holds(role: WsRole, verb: &str, kind: &str) -> bool {
    match role {
        WsRole::Admin => verb != "run_code",
        // The kinds `decision::Role::gives` names: an operator makes no project, for one, without a grant.
        WsRole::Operator => {
            matches!(verb, "use" | "run")
                || (verb == "create" && matches!(kind, "catalog" | "compute" | "job"))
        }
        WsRole::Viewer => verb == "use" || (verb == "run" && kind == "compute"),
    }
}

/// A store failure: `unavailable` when the database cannot be reached, or when a lock was waited for too long or in a
/// deadlock, which rolls the caller's transaction back (retry); `internal` otherwise.
pub(crate) fn failure(error: &StoreError) -> ApiError {
    if let StoreError::Database(sqlx::Error::Database(db)) = error
        && matches!(db.code().as_deref(), Some("55P03" | "40P01"))
    {
        return ApiError::new(
            ErrorCode::Unavailable,
            "Another change of the same objects was running, so this request was not completed.",
        )
        .with_hint("Send the request again.")
        .with_cause(krishiv_platform_api::store_cause(error));
    }
    let unreachable = matches!(
        error,
        StoreError::Database(
            sqlx::Error::PoolTimedOut | sqlx::Error::Io(_) | sqlx::Error::PoolClosed
        )
    );
    if unreachable {
        ApiError::new(
            ErrorCode::Unavailable,
            "Krishiv is not available right now. Try again in a minute.",
        )
        .with_cause(krishiv_platform_api::store_cause(error))
    } else {
        ApiError::new(ErrorCode::Internal, "This did not finish. Try again. If it keeps happening, send the support id to your admin.")
            .with_cause(krishiv_platform_api::store_cause(error))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts(org_admin: bool, member: bool, roles: &[WsRole]) -> Facts {
        Facts {
            active: true,
            org_admin,
            exists: true,
            live: true,
            member,
            roles: roles.to_vec(),
            org_manage: false,
        }
    }

    #[test]
    fn a_manage_holder_calls_its_team_and_service_principal_routes_only() {
        let mut holder = facts(false, false, &[]);
        holder.org_manage = true;
        let person = facts(false, false, &[]);
        for kind in ["team", "service_principal"] {
            let org = Place::Organization(false);
            assert_eq!(rule(&holder, org, "manage", kind), Outcome::Allowed);
            assert_eq!(rule(&person, org, "manage", kind), Outcome::Denied);
            assert_eq!(
                rule(&facts(true, false, &[]), org, "manage", kind),
                Outcome::Allowed
            );
        }
        // The grant gives nothing on the organization itself, nor another verb.
        for (verb, kind) in [
            ("manage", "organization"),
            ("use", "team"),
            ("read", "team"),
        ] {
            assert_eq!(
                rule(&holder, Place::Organization(false), verb, kind),
                Outcome::Denied
            );
        }
        let mut inactive = holder.clone();
        inactive.active = false;
        assert_eq!(
            rule(&inactive, Place::Organization(false), "manage", "team"),
            Outcome::Denied
        );
    }

    #[test]
    fn the_audit_trail_of_a_workspace_is_open_to_its_members_and_the_organizations_admin() {
        let on = |f: &Facts| rule(f, Place::Workspace, "use", "audit");
        assert_eq!(on(&facts(true, false, &[])), Outcome::Allowed);
        assert_eq!(on(&facts(false, true, &[])), Outcome::Allowed);
        assert_eq!(
            on(&facts(false, false, &[WsRole::Viewer])),
            Outcome::Allowed
        );
        assert_eq!(on(&facts(false, false, &[])), Outcome::Hidden);
        // It gives the organization's admin no other `use` there.
        assert_eq!(
            rule(
                &facts(true, false, &[]),
                Place::Workspace,
                "use",
                "workspace"
            ),
            Outcome::Denied
        );
        let mut deleted = facts(true, false, &[]);
        deleted.live = false;
        assert_eq!(on(&deleted), Outcome::Hidden);
    }

    #[test]
    fn an_organization_admin_belongs_to_a_workspace_by_membership_or_a_role_only() {
        for org_admin in [false, true] {
            assert!(!belongs(&facts(org_admin, false, &[])));
            assert!(belongs(&facts(org_admin, false, &[WsRole::Viewer])));
            let member = facts(org_admin, true, &[]);
            assert!(belongs(&member));
            let mut inactive = member.clone();
            inactive.active = false;
            assert!(!belongs(&inactive));
            let mut deleted = member;
            deleted.live = false;
            assert!(!belongs(&deleted));
        }
        assert_eq!(standing(&facts(true, false, &[])), Standing::Admin);
    }

    #[test]
    fn an_org_object_is_named_by_its_parameter_of_its_kind() {
        let team = Uuid::new_v4();
        let wire = TeamId::from_uuid(team).to_string();
        let params = vec![("team".to_owned(), wire.clone())];
        assert_eq!(org_object("team", &params), Some(("team", team)));
        assert_eq!(org_object("service_principal", &params), None);
        assert_eq!(org_object("organization", &params), None);
        let bad = vec![("team".to_owned(), "nope".to_owned())];
        assert_eq!(org_object("team", &bad), None);
        let sp = Uuid::new_v4();
        let params = vec![(
            "service_principal".to_owned(),
            ServicePrincipalId::from_uuid(sp).to_string(),
        )];
        assert_eq!(
            org_object("service_principal", &params),
            Some(("service_principal", sp))
        );
    }

    #[test]
    fn an_inactive_principal_is_denied_everything() {
        let mut f = facts(true, true, &[WsRole::Admin]);
        f.active = false;
        for (place, verb, kind) in [
            (Place::Organization(false), "use", "organization"),
            (Place::Workspace, "use", "workspace"),
            (Place::Other, "use", "principal"),
        ] {
            assert_eq!(rule(&f, place, verb, kind), Outcome::Denied);
        }
    }

    #[test]
    fn the_organization_routes_are_the_admins_but_its_use() {
        let admin = facts(true, false, &[]);
        let person = facts(false, false, &[]);
        let org = Place::Organization(false);
        assert_eq!(
            rule(&admin, org, "manage", "organization"),
            Outcome::Allowed
        );
        assert_eq!(rule(&admin, org, "manage", "object"), Outcome::Allowed);
        assert_eq!(rule(&person, org, "use", "organization"), Outcome::Allowed);
        assert_eq!(
            rule(&person, org, "manage", "organization"),
            Outcome::Denied
        );
        assert_eq!(rule(&person, org, "manage", "workspace"), Outcome::Denied);
        // `/org/workspaces/{ws}` of a deleted workspace: the organization admin is let through (`GET` by id,
        // `:restore`; tenancy.md section 7), the handler answering by its state.
        let ws = Place::Organization(true);
        let mut deleted = admin.clone();
        deleted.live = false;
        assert_eq!(
            rule(&deleted, ws, "manage", "organization"),
            Outcome::Allowed
        );
        assert_eq!(rule(&deleted, ws, "use", "workspace"), Outcome::Allowed);
        // None of the organization's workspaces.
        let mut absent = deleted.clone();
        absent.exists = false;
        assert_eq!(rule(&absent, ws, "manage", "organization"), Outcome::Hidden);
        assert_eq!(rule(&absent, ws, "use", "workspace"), Outcome::Hidden);
    }

    /// An `/org/workspaces/{ws}` entry asking a verb on the `workspace` kind (`GET`: `use`, the rename:
    /// `manage`) is also the workspace's own: decided by its roles for a caller who is not the organization admin.
    #[test]
    fn the_workspace_entries_under_org_go_by_the_workspace_roles() {
        let ws = Place::Organization(true);
        let member = facts(false, true, &[]);
        assert_eq!(rule(&member, ws, "use", "workspace"), Outcome::Allowed);
        assert_eq!(rule(&member, ws, "manage", "workspace"), Outcome::Denied);
        let viewer = facts(false, false, &[WsRole::Viewer]);
        assert_eq!(rule(&viewer, ws, "use", "workspace"), Outcome::Allowed);
        let ws_admin = facts(false, true, &[WsRole::Admin]);
        assert_eq!(rule(&ws_admin, ws, "manage", "workspace"), Outcome::Allowed);
        // Delete, restore and retry ask `manage organization`: the organization admin's only.
        assert_eq!(
            rule(&ws_admin, ws, "manage", "organization"),
            Outcome::Denied
        );
        // A stranger, or a deleted workspace, is absent.
        let stranger = facts(false, false, &[]);
        assert_eq!(rule(&stranger, ws, "use", "workspace"), Outcome::Hidden);
        let mut deleted = ws_admin.clone();
        deleted.live = false;
        assert_eq!(rule(&deleted, ws, "manage", "workspace"), Outcome::Hidden);
    }

    #[test]
    fn a_workspace_goes_by_its_roles() {
        let ws = Place::Workspace;
        let viewer = facts(false, true, &[WsRole::Viewer]);
        assert_eq!(rule(&viewer, ws, "use", "workspace"), Outcome::Allowed);
        assert_eq!(rule(&viewer, ws, "run", "compute"), Outcome::Allowed);
        assert_eq!(rule(&viewer, ws, "run", "job"), Outcome::Denied);
        assert_eq!(rule(&viewer, ws, "manage", "workspace"), Outcome::Denied);

        let operator = facts(false, true, &[WsRole::Operator]);
        assert_eq!(rule(&operator, ws, "run", "job"), Outcome::Allowed);
        for kind in ["catalog", "compute", "job"] {
            assert_eq!(rule(&operator, ws, "create", kind), Outcome::Allowed);
        }
        // Not the operator role's (access model section 5): an admin's, or a grant's.
        for kind in ["project", "connection", "app"] {
            assert_eq!(rule(&operator, ws, "create", kind), Outcome::Denied);
        }
        assert_eq!(rule(&operator, ws, "read", "job"), Outcome::Denied);
        assert_eq!(rule(&operator, ws, "manage", "workspace"), Outcome::Denied);

        let admin = facts(false, true, &[WsRole::Admin]);
        for (verb, kind) in [
            ("manage", "workspace"),
            ("manage", "object"),
            ("read", "job"),
            ("write", "table"),
            ("create", "project"),
        ] {
            assert_eq!(
                rule(&admin, ws, verb, kind),
                Outcome::Allowed,
                "{verb} {kind}"
            );
        }
        assert_eq!(rule(&admin, ws, "run_code", "workspace"), Outcome::Denied);

        let member = facts(false, true, &[]);
        assert_eq!(rule(&member, ws, "use", "workspace"), Outcome::Allowed);
        assert_eq!(rule(&member, ws, "run", "compute"), Outcome::Denied);
        // A role binding without the membership row still shows the workspace.
        let bound = facts(false, false, &[WsRole::Viewer]);
        assert_eq!(rule(&bound, ws, "use", "workspace"), Outcome::Allowed);
    }

    #[test]
    fn the_organization_admin_manages_a_workspace_but_has_no_data_right_in_it() {
        let ws = Place::Workspace;
        let admin = facts(true, false, &[]);
        assert_eq!(rule(&admin, ws, "manage", "workspace"), Outcome::Allowed);
        assert_eq!(rule(&admin, ws, "manage", "object"), Outcome::Allowed);
        assert_eq!(rule(&admin, ws, "use", "workspace"), Outcome::Denied);
        assert_eq!(rule(&admin, ws, "run", "compute"), Outcome::Denied);
        assert_eq!(rule(&admin, ws, "read", "table"), Outcome::Denied);
    }

    #[test]
    fn a_stranger_or_a_gone_workspace_is_absent() {
        let ws = Place::Workspace;
        let stranger = facts(false, false, &[]);
        assert_eq!(rule(&stranger, ws, "use", "workspace"), Outcome::Hidden);
        assert_eq!(rule(&stranger, ws, "manage", "workspace"), Outcome::Hidden);
        let mut gone = facts(true, true, &[WsRole::Admin]);
        gone.live = false;
        assert_eq!(rule(&gone, ws, "use", "workspace"), Outcome::Hidden);
    }

    #[test]
    fn the_own_principal_and_nothing_outside_a_place() {
        let person = facts(false, false, &[]);
        assert_eq!(
            rule(&person, Place::Other, "use", "principal"),
            Outcome::Allowed
        );
        assert_eq!(
            rule(&person, Place::Other, "manage", "principal"),
            Outcome::Denied
        );
        assert_eq!(
            rule(&person, Place::Other, "use", "compute"),
            Outcome::Denied
        );
    }
    #[test]
    fn only_an_active_workspace_admin_of_a_live_workspace_is_the_iceberg_admin() {
        assert!(is_workspace_admin(&facts(false, true, &[WsRole::Admin])));
        let mut inactive = facts(false, true, &[WsRole::Admin]);
        inactive.active = false;
        assert!(!is_workspace_admin(&inactive));
        let mut deleted = facts(false, true, &[WsRole::Admin]);
        deleted.live = false;
        assert!(!is_workspace_admin(&deleted));
        assert!(!is_workspace_admin(&facts(
            false,
            true,
            &[WsRole::Viewer, WsRole::Operator]
        )));
        assert!(!is_workspace_admin(&facts(false, true, &[])));
        // The organization admin holds no data right in a workspace.
        assert!(!is_workspace_admin(&facts(true, false, &[])));
    }

    #[test]
    fn a_database_that_cannot_be_reached_is_unavailable() {
        for error in [
            sqlx::Error::PoolTimedOut,
            sqlx::Error::PoolClosed,
            sqlx::Error::Io(std::io::ErrorKind::ConnectionRefused.into()),
        ] {
            let error = failure(&StoreError::Database(error));
            assert_eq!(error.code(), ErrorCode::Unavailable);
            assert_eq!(
                error.message(),
                "Krishiv is not available right now. Try again in a minute."
            );
            assert!(error.cause().is_some());
        }
    }
}
