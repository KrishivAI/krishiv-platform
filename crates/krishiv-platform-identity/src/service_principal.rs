// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The organization's service principals (`principals` of kind `service`,
//! `/org/service-principals`; ID1-5): the reads and changes behind [`crate::org::SERVICE_PRINCIPALS`]
//! to [`crate::org::SERVICE_PRINCIPAL_REACTIVATE`]. Each works in the caller's organization transaction, so the
//! handler writes its audit record in the same one.
//!
//! **Deactivate** deletes the service principal's API tokens and its MCP token ids in the
//! same transaction. `mcp_token_ids` is a workspace table (`tenancy_apply('mcp_token_ids', 'workspace')`): its
//! policy reads `krishiv.workspace_id`, so an organization transaction sees none of its rows. The delete sets
//! that setting to each of the organization's workspaces in turn (transaction-local) and clears it after, so the
//! handler's later statements run as before (the setting is read first and put back, not cleared).
//!
//! **Delete** removes the API tokens, the MCP token ids, the organization grants whose object is the service
//! principal (`MANAGE` on it, as a team's delete removes those on the team) and the row. It refuses one that still
//! holds grants, role bindings or memberships, or owns a live object of a registered owned kind
//! (`krishiv_platform_store::owned`; `409`, [`Refused::InUse`]): those are removed or moved through their own
//! routes, which raise the permission versions and send the events a bare delete would skip, and an owner id
//! that names no row could not be listed or reassigned again. Objects in the trash keep the id, as a
//! deactivated person's do. **A deleted workspace** answers no route, so nothing in it refuses the delete: its
//! grants, role bindings and memberships of the service principal are deleted with it, and its objects keep the id.
//!
//! **State events.** Deactivate, reactivate and delete write `principal.state_changed` and raise every
//! workspace's permission version in the same transaction (module `principal_state`). Deactivate and reactivate
//! hold the row `FOR NO KEY UPDATE`, which a concurrent grant's or role binding's foreign-key check (`FOR KEY
//! SHARE`) does not wait on, so they never cross a grant write that holds a workspace's version row. Delete holds
//! it `FOR UPDATE` from the start, so no grant, binding or membership of the principal can land after its count;
//! a role binding that already holds a workspace's version row and waits on the principal's row then deadlocks
//! with the delete's version raise, and Postgres aborts one of the two (either outcome is consistent).
//!
//! A no-op (deactivating a deactivated one, reactivating an active one)
//! answers the row as it is with `wrote = false`: no version raise and no record.
//!
//! **Managed service principals** (`principals.managed_by`, phase 3) do not exist yet, so nothing here refuses one.

use krishiv_platform_api::IfMatch;
use krishiv_platform_store::owned::{self, OwnedKind};
use krishiv_platform_store::{StoreError, TenantTx};
use krishiv_platform_types::names::{ResourceNameError, resource_name_key};
use krishiv_platform_types::{PlatformId as _, ServicePrincipalId};
use sqlx::PgConnection;
use uuid::Uuid;

use crate::org::{Named, ServicePrincipal};
use crate::principal_state::{
    self, Change, GRANTS_DELETE, set_workspace, workspace_setting, workspaces, workspaces_by_state,
};

/// The unique index that refuses a second service principal of one fold.
const NAME_INDEX: &str = "principals_service_name";

/// Why a change was not made; nothing was written.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Refused {
    /// No service principal of that id in the organization (`404`).
    #[error("no such service principal")]
    NotFound,
    /// `If-Match` names another version (`412`).
    #[error("the service principal has another version")]
    StaleVersion,
    /// A delete of a service principal that still holds grants, role bindings or memberships (`409
    /// principal_in_use`): the tables that hold them, in a fixed order. Each goes through its own route first,
    /// which raises the permission versions and sends the `grant.revoked`, `membership.ended` and
    /// `team.member_removed` events a bare delete here would skip.
    /// `owned` (last) names live objects it owns of a registered kind.
    #[error("the service principal still holds {0:?}")]
    InUse(Vec<&'static str>),
    /// Another service principal has the name's fold (`409`); the name as asked.
    #[error("a service principal named {0:?} exists")]
    NameTaken(String),
    /// The name is not one a resource takes (`400`): the name as asked and why.
    #[error("{name:?}: {why}")]
    Name {
        /// The name as asked.
        name: String,
        /// The rule it breaks.
        why: ResourceNameError,
    },
}

/// A row as the reads select it: id, name, state, version, `created_at` (RFC 3339).
type Row = (Uuid, String, String, i64, String);

/// The columns of a [`Row`], as a literal (`sqlx` takes a `'static` statement).
macro_rules! columns {
    () => {
        "id, name, state, version, \
         to_char(created_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"')"
    };
}

fn service_principal(row: Row) -> ServicePrincipal {
    let (id, name, state, version, created_at) = row;
    ServicePrincipal {
        id: ServicePrincipalId::from_uuid(id),
        name,
        deactivated: state == "deactivated",
        version,
        created_at,
    }
}

/// One page of the organization's service principals by name key, then id, after `after` (the last item's name
/// key and id); the second value is whether more follow. `size` is at least 1 (the handler's `PageSize`).
///
/// # Errors
/// A database refusal.
pub async fn list(
    conn: &mut PgConnection,
    org_id: Uuid,
    after: Option<(&str, Uuid)>,
    size: u32,
) -> Result<(Vec<ServicePrincipal>, bool), sqlx::Error> {
    let mut rows: Vec<Row> = sqlx::query_as(concat!(
        "SELECT ",
        columns!(),
        " FROM principals WHERE org_id = $1 AND kind = 'service' \
         AND ($2::text IS NULL OR (name_key, id) > ($2, $3)) ORDER BY name_key, id LIMIT $4"
    ))
    .bind(org_id)
    .bind(after.map(|(key, _)| key))
    .bind(after.map(|(_, id)| id))
    .bind(i64::from(size) + 1)
    .fetch_all(&mut *conn)
    .await?;
    let size = usize::try_from(size).unwrap_or(usize::MAX);
    let more = rows.len() > size;
    rows.truncate(size);
    Ok((rows.into_iter().map(service_principal).collect(), more))
}

/// One service principal of the organization; `None` for no service principal of that id.
///
/// # Errors
/// A database refusal.
pub async fn get(
    conn: &mut PgConnection,
    org_id: Uuid,
    id: ServicePrincipalId,
) -> Result<Option<ServicePrincipal>, sqlx::Error> {
    let row: Option<Row> = sqlx::query_as(concat!(
        "SELECT ",
        columns!(),
        " FROM principals WHERE org_id = $1 AND id = $2 AND kind = 'service'"
    ))
    .bind(org_id)
    .bind(id.as_uuid())
    .fetch_optional(&mut *conn)
    .await?;
    Ok(row.map(service_principal))
}

/// Whether another service principal than `except` has the fold `key`.
async fn name_taken(
    conn: &mut PgConnection,
    org_id: Uuid,
    key: &str,
    except: Option<Uuid>,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM principals WHERE org_id = $1 AND kind = 'service' AND name_key = $2 \
         AND id IS DISTINCT FROM $3)",
    )
    .bind(org_id)
    .bind(key)
    .bind(except)
    .fetch_one(&mut *conn)
    .await
}

/// A unique violation on [`NAME_INDEX`] (a create or rename that raced another) as [`Refused::NameTaken`].
fn raced(error: sqlx::Error, name: &str) -> Result<Result<ServicePrincipal, Refused>, sqlx::Error> {
    if error
        .as_database_error()
        .is_some_and(|d| d.constraint() == Some(NAME_INDEX))
    {
        Ok(Err(Refused::NameTaken(name.to_owned())))
    } else {
        Err(error)
    }
}

/// Makes a service principal, active.
///
/// # Errors
/// A database refusal.
pub async fn create(
    conn: &mut PgConnection,
    org_id: Uuid,
    new: &Named,
) -> Result<Result<ServicePrincipal, Refused>, sqlx::Error> {
    let name = &new.name;
    let key = match resource_name_key(name) {
        Ok(key) => key,
        Err(why) => {
            return Ok(Err(Refused::Name {
                name: name.clone(),
                why,
            }));
        }
    };
    if name_taken(conn, org_id, &key, None).await? {
        return Ok(Err(Refused::NameTaken(name.clone())));
    }
    let id = ServicePrincipalId::from_uuid(Uuid::new_v4());
    let made: Result<Row, sqlx::Error> = sqlx::query_as(concat!(
        "INSERT INTO principals (org_id, id, kind, name, name_key) VALUES ($1, $2, 'service', $3, $4) RETURNING ",
        columns!(),
        ""
    ))
    .bind(org_id)
    .bind(id.as_uuid())
    .bind(name)
    .bind(&key)
    .fetch_one(&mut *conn)
    .await;
    match made {
        Ok(row) => Ok(Ok(service_principal(row))),
        Err(e) => raced(e, name),
    }
}

/// Renames a service principal (a merge patch of [`Named`]); the same name keeps the version, also a name older than the
/// naming rules. The second value is whether a row was written.
///
/// # Errors
/// A database refusal.
pub async fn rename(
    conn: &mut PgConnection,
    org_id: Uuid,
    id: ServicePrincipalId,
    if_match: &IfMatch,
    patch: &Named,
) -> Result<Result<(ServicePrincipal, bool), Refused>, sqlx::Error> {
    let name = &patch.name;
    let current = match locked(conn, org_id, id, Some(if_match), Lock::NoKey).await? {
        Ok(current) => current,
        Err(refused) => return Ok(Err(refused)),
    };
    if current.name == *name {
        return Ok(Ok((current, false)));
    }
    let key = match resource_name_key(name) {
        Ok(key) => key,
        Err(why) => {
            return Ok(Err(Refused::Name {
                name: name.clone(),
                why,
            }));
        }
    };
    if name_taken(conn, org_id, &key, Some(id.as_uuid())).await? {
        return Ok(Err(Refused::NameTaken(name.clone())));
    }
    let changed: Result<Row, sqlx::Error> = sqlx::query_as(concat!(
        "UPDATE principals SET name = $3, name_key = $4, version = version + 1 \
         WHERE org_id = $1 AND id = $2 RETURNING ",
        columns!(),
        ""
    ))
    .bind(org_id)
    .bind(id.as_uuid())
    .bind(name)
    .bind(&key)
    .fetch_one(&mut *conn)
    .await;
    Ok(match changed {
        Ok(row) => Ok((service_principal(row), true)),
        Err(e) => raced(e, name)?.map(|sp| (sp, true)),
    })
}

/// Deactivates a service principal and deletes its API tokens and MCP token ids (see the module doc). An already
/// deactivated one is answered as it is; the second value is whether a row was written. `actor` is who did it,
/// for the `principal.state_changed` event.
///
/// # Errors
/// A database refusal.
pub async fn deactivate(
    conn: &mut TenantTx,
    org_id: Uuid,
    id: ServicePrincipalId,
    actor: Uuid,
) -> Result<Result<(ServicePrincipal, bool), Refused>, StoreError> {
    let current = match locked(conn, org_id, id, None, Lock::NoKey).await? {
        Ok(current) => current,
        Err(refused) => return Ok(Err(refused)),
    };
    if current.deactivated {
        return Ok(Ok((current, false)));
    }
    sqlx::query("DELETE FROM api_tokens WHERE org_id = $1 AND principal_id = $2")
        .bind(org_id)
        .bind(id.as_uuid())
        .execute(&mut **conn)
        .await?;
    in_each_workspace(
        conn,
        org_id,
        id.as_uuid(),
        &["DELETE FROM mcp_token_ids WHERE org_id = $1 AND principal_id = $2"],
    )
    .await?;
    let sp = set_state(conn, org_id, id, "deactivated").await?;
    principal_state::announce(conn, org_id, id.as_uuid(), actor, Change::Deactivated).await?;
    Ok(Ok((sp, true)))
}

/// Makes a deactivated service principal active again and records when (`reactivated_at`); its deleted tokens stay
/// deleted, its trust rules are in force again. An active one is answered
/// as it is; the second value is whether a row was written. `actor` is who did it, for the event.
///
/// # Errors
/// A database refusal.
pub async fn reactivate(
    conn: &mut TenantTx,
    org_id: Uuid,
    id: ServicePrincipalId,
    actor: Uuid,
) -> Result<Result<(ServicePrincipal, bool), Refused>, StoreError> {
    let current = match locked(conn, org_id, id, None, Lock::NoKey).await? {
        Ok(current) => current,
        Err(refused) => return Ok(Err(refused)),
    };
    if !current.deactivated {
        return Ok(Ok((current, false)));
    }
    let sp = set_state(conn, org_id, id, "active").await?;
    // A subject token issued before this is never exchanged: a token stolen before the deactivation stays out.
    sqlx::query("UPDATE principals SET reactivated_at = now() WHERE org_id = $1 AND id = $2")
        .bind(org_id)
        .bind(id.as_uuid())
        .execute(&mut **conn)
        .await?;
    principal_state::announce(conn, org_id, id.as_uuid(), actor, Change::Reactivated).await?;
    Ok(Ok((sp, true)))
}

/// The organization tables that hold a service principal's rights, with the statement that counts its rows.
const HOLDINGS_ORG: &[(&str, &str)] = &[
    (
        "org_grants",
        "SELECT count(*) FROM org_grants WHERE org_id = $1 AND grantee_id = $2",
    ),
    (
        "org_role_bindings",
        "SELECT count(*) FROM org_role_bindings WHERE org_id = $1 AND principal_id = $2",
    ),
    (
        "team_members",
        "SELECT count(*) FROM team_members WHERE org_id = $1 AND principal_id = $2",
    ),
];

/// The workspace tables that hold a service principal's rights (read once per workspace, see the module doc).
const HOLDINGS_WORKSPACE: &[(&str, &str)] = &[
    (
        "grants",
        "SELECT count(*) FROM grants WHERE org_id = $1 AND grantee_id = $2",
    ),
    (
        "role_bindings",
        "SELECT count(*) FROM role_bindings WHERE org_id = $1 AND principal_id = $2",
    ),
    (
        "workspace_members",
        "SELECT count(*) FROM workspace_members WHERE org_id = $1 AND principal_id = $2",
    ),
];

/// Deletes a service principal at the `If-Match` version, with its API tokens, trust rules, MCP token ids and the organization
/// grants on it. One that still holds grants, role bindings or memberships, or owns a live object of `kinds`, is
/// [`Refused::InUse`] and nothing is written. The answer is the row as
/// it was, for the handler's record. `actor` is who did it, for the `principal.state_changed` event.
///
/// # Errors
/// A database refusal.
pub async fn delete(
    conn: &mut TenantTx,
    org_id: Uuid,
    id: ServicePrincipalId,
    if_match: &IfMatch,
    actor: Uuid,
    kinds: &[OwnedKind],
) -> Result<Result<ServicePrincipal, Refused>, StoreError> {
    let gone = match locked(conn, org_id, id, Some(if_match), Lock::Key).await? {
        Ok(current) => current,
        Err(refused) => return Ok(Err(refused)),
    };
    let mut held = Vec::new();
    for (table, count) in HOLDINGS_ORG {
        if counted(conn, count, org_id, id).await? > 0 {
            held.push(*table);
        }
    }
    let mut owns = false;
    let saved = workspace_setting(conn).await?;
    for workspace in workspaces_by_state(conn, org_id, false).await? {
        set_workspace(conn, &workspace.to_string()).await?;
        for (table, count) in HOLDINGS_WORKSPACE {
            if !held.contains(table) && counted(conn, count, org_id, id).await? > 0 {
                held.push(*table);
            }
        }
        owns = owns
            || !owned::owned(conn, kinds, org_id, workspace, id.as_uuid())
                .await?
                .is_empty();
    }
    set_workspace(conn, &saved).await?;
    if owns {
        held.push("owned");
    }
    if !held.is_empty() {
        return Ok(Err(Refused::InUse(held)));
    }
    // Its trust rules go with it, and their exchange tokens with them (`ON DELETE CASCADE`).
    for statement in [
        "DELETE FROM api_tokens WHERE org_id = $1 AND principal_id = $2",
        "DELETE FROM trust_rules WHERE org_id = $1 AND principal_id = $2",
    ] {
        sqlx::query(statement)
            .bind(org_id)
            .bind(id.as_uuid())
            .execute(&mut **conn)
            .await?;
    }
    sqlx::query(
        "DELETE FROM org_grants WHERE org_id = $1 \
         AND object_type = 'service_principal' AND object_id = $2::text",
    )
    .bind(org_id)
    .bind(id.as_uuid())
    .execute(&mut **conn)
    .await?;
    in_each_workspace(
        conn,
        org_id,
        id.as_uuid(),
        &["DELETE FROM mcp_token_ids WHERE org_id = $1 AND principal_id = $2"],
    )
    .await?;
    // What it holds in a deleted workspace goes with it: no route reaches it there, and the rows name this one.
    for workspace in workspaces_by_state(conn, org_id, true).await? {
        set_workspace(conn, &workspace.to_string()).await?;
        for statement in [
            GRANTS_DELETE,
            "DELETE FROM role_bindings WHERE org_id = $1 AND principal_id = $2",
            "DELETE FROM workspace_members WHERE org_id = $1 AND principal_id = $2",
        ] {
            sqlx::query(statement)
                .bind(org_id)
                .bind(id.as_uuid())
                .execute(&mut **conn)
                .await?;
        }
    }
    set_workspace(conn, &saved).await?;
    principal_state::announce(conn, org_id, id.as_uuid(), actor, Change::Removed).await?;
    sqlx::query("DELETE FROM principals WHERE org_id = $1 AND id = $2 AND kind = 'service'")
        .bind(org_id)
        .bind(id.as_uuid())
        .execute(&mut **conn)
        .await?;
    Ok(Ok(gone))
}

async fn counted(
    conn: &mut PgConnection,
    statement: &'static str,
    org_id: Uuid,
    id: ServicePrincipalId,
) -> Result<i64, sqlx::Error> {
    let (n,): (i64,) = sqlx::query_as(statement)
        .bind(org_id)
        .bind(id.as_uuid())
        .fetch_one(&mut *conn)
        .await?;
    Ok(n)
}

/// Runs each statement (`$1` the organization, `$2` the principal `id`) once per workspace of the
/// organization, with `krishiv.workspace_id` set to it; the setting is put back as it was after.
pub(crate) async fn in_each_workspace(
    conn: &mut PgConnection,
    org_id: Uuid,
    id: Uuid,
    statements: &[&'static str],
) -> Result<(), sqlx::Error> {
    let saved = workspace_setting(conn).await?;
    for workspace in workspaces(conn, org_id).await? {
        set_workspace(conn, &workspace.to_string()).await?;
        for &statement in statements {
            sqlx::query(statement)
                .bind(org_id)
                .bind(id)
                .execute(&mut *conn)
                .await?;
        }
    }
    set_workspace(conn, &saved).await
}

async fn set_state(
    conn: &mut PgConnection,
    org_id: Uuid,
    id: ServicePrincipalId,
    state: &str,
) -> Result<ServicePrincipal, sqlx::Error> {
    let row: Row = sqlx::query_as(concat!(
        "UPDATE principals SET state = $3, version = version + 1 WHERE org_id = $1 AND id = $2 RETURNING ",
        columns!(),
        ""
    ))
    .bind(org_id)
    .bind(id.as_uuid())
    .bind(state)
    .fetch_one(&mut *conn)
    .await?;
    Ok(service_principal(row))
}

/// Locks the service principal's row until the transaction ends and answers it; `None` for no service principal of
/// that id. A token is made under this lock, so a deactivate (which takes the same lock) cannot run between the
/// check and the commit and leave a live token on a deactivated service principal.
///
/// # Errors
/// A database refusal.
pub async fn held(
    conn: &mut PgConnection,
    org_id: Uuid,
    id: ServicePrincipalId,
) -> Result<Option<ServicePrincipal>, sqlx::Error> {
    Ok(locked(conn, org_id, id, None, Lock::NoKey).await?.ok())
}

/// How [`locked`] holds the row (see the module doc).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Lock {
    /// `FOR NO KEY UPDATE`: a foreign-key check of a new grant, binding or membership does not wait on it.
    NoKey,
    /// `FOR UPDATE`: nothing that names the principal by a foreign key lands until the transaction ends.
    Key,
}

/// Locks the service principal's row and answers it, its version checked against `if_match` when given.
async fn locked(
    conn: &mut PgConnection,
    org_id: Uuid,
    id: ServicePrincipalId,
    if_match: Option<&IfMatch>,
    lock: Lock,
) -> Result<Result<ServicePrincipal, Refused>, sqlx::Error> {
    let statement = match lock {
        Lock::NoKey => concat!(
            "SELECT ",
            columns!(),
            " FROM principals WHERE org_id = $1 AND id = $2 AND kind = 'service' FOR NO KEY UPDATE"
        ),
        Lock::Key => concat!(
            "SELECT ",
            columns!(),
            " FROM principals WHERE org_id = $1 AND id = $2 AND kind = 'service' FOR UPDATE"
        ),
    };
    let row: Option<Row> = sqlx::query_as(statement)
        .bind(org_id)
        .bind(id.as_uuid())
        .fetch_optional(&mut *conn)
        .await?;
    let Some(current) = row.map(service_principal) else {
        return Ok(Err(Refused::NotFound));
    };
    if if_match.is_some_and(|m| {
        m.check(u64::try_from(current.version).unwrap_or_default())
            .is_err()
    }) {
        return Ok(Err(Refused::StaleVersion));
    }
    Ok(Ok(current))
}
