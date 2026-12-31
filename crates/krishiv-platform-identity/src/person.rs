// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The changes to the organization's people (ID1-5) behind [`crate::people_routes`]: add a `pending` person, rename
//! one, and the state checks of `:reinvite`, the reset of `:reset-credentials`, and `:deactivate` (with
//! `reassign_to`) / `:reactivate`, which go through `principal_state::announce` as a service principal's do. Each
//! works in the caller's organization transaction, so the handler writes its audit record and the invitation
//! (`invitation::issue`) in the same one. The reads are [`crate::people`]'s.
//!
//! **An address** is one person's among the people who are not deactivated: the add answers
//! [`Refused::AddressTaken`] for a taken `email_key`, and the index `principals_live_email` refuses the second of
//! two adds that race (answered the same). The address is the admin's to set and is not patched here.
//!
//! **Locks.** A rename and a reinvite hold the person's row `FOR NO KEY UPDATE`: a rename raises the version, and
//! a reinvite must see the state its code is for until it commits.

use krishiv_platform_api::IfMatch;
use krishiv_platform_store::owned::{self, Owned, OwnedKind};
use krishiv_platform_store::{StoreError, TenantTx, ways_in};
use sqlx::PgConnection;
use uuid::Uuid;

use krishiv_platform_types::{PersonId, PlatformId as _, ServicePrincipalId, TeamId};

use crate::principal_state::{self, Change};

use crate::org::{NewPerson, Person, PersonPatch, PersonState};

/// The index of the one-address rule.
const EMAIL_INDEX: &str = "principals_live_email";

/// Why a change was not made; nothing was written.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Refused {
    /// No person of that id in the organization (`404`).
    #[error("no such person")]
    NotFound,
    /// `If-Match` names another version (`412`).
    #[error("the person has another version")]
    StaleVersion,
    /// A person who is not deactivated has the address (`409`).
    #[error("the address is another person's")]
    AddressTaken,
    /// The person is not `pending` (`409 person_not_pending`).
    #[error("the person is not pending")]
    NotPending,
    /// The person is not `active`: a reset is for a person who has signed in (`409 person_not_active`).
    #[error("the person is not active")]
    NotActive,
    /// The person is the organization's last active admin (`409 last_admin`).
    #[error("the person is the last organization admin")]
    LastAdmin,
    /// The person holds `org_admin` and, active again, would have no way to sign in under the organization's
    /// `sign_in.methods` (`409 admins_would_lose_access`): their id and name.
    #[error("the person would be an organization admin with no way to sign in")]
    NoWayIn(Uuid, String),
    /// `reassign_to` names the person being deactivated (`400 reassign_self`).
    #[error("the new owner is the person being deactivated")]
    ReassignSelf,
    /// `reassign_to` names no principal of the organization (`400 reassign_unknown`).
    #[error("the new owner is no principal of the organization")]
    ReassignUnknown,
    /// `reassign_to` names a `pending` or deactivated principal (`400 reassign_inactive`).
    #[error("the new owner is not active")]
    ReassignInactive,
    /// `reassign_to` names a team: an owner is a person or a service principal (`400 reassign_kind`). An agent's id
    /// parses as none of the three kinds and is [`Self::ReassignUnknown`]; the managed service principal (phase 3)
    /// comes back here.
    #[error("the new owner is not a person or a service principal")]
    ReassignKind,
    /// The new owner is not a member of these workspaces, where the person owns objects
    /// (`409 reassign_not_member`).
    #[error("the new owner is not a member of every owning workspace")]
    ReassignNotMember(Vec<Uuid>),
    /// A field is not valid (`400`): the field's name and the problem.
    #[error("{field}: {problem}")]
    Invalid {
        /// The field.
        field: &'static str,
        /// What is wrong.
        problem: String,
    },
}

/// Adds a `pending` person; the answer is the person as the list shows them (no teams, no workspaces, no sign-in
/// yet), read in this transaction so the handler answers before the commit.
///
/// # Errors
/// The database.
pub async fn add(
    conn: &mut PgConnection,
    org_id: Uuid,
    new: &NewPerson,
) -> Result<Result<Person, Refused>, sqlx::Error> {
    let name = match crate::setup::valid_name("name", &new.name) {
        Ok(name) => name,
        Err(problem) => {
            return Ok(Err(Refused::Invalid {
                field: "name",
                problem,
            }));
        }
    };
    let (email, email_key) = match crate::setup::valid_email(&new.email) {
        Ok(found) => found,
        Err(problem) => {
            return Ok(Err(Refused::Invalid {
                field: "email",
                problem,
            }));
        }
    };
    let taken: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM principals WHERE org_id = $1 AND kind = 'person' \
         AND state <> 'deactivated' AND email_key = $2)",
    )
    .bind(org_id)
    .bind(&email_key)
    .fetch_one(&mut *conn)
    .await?;
    if taken {
        return Ok(Err(Refused::AddressTaken));
    }
    let id = Uuid::new_v4();
    let made: Result<(i64, String), sqlx::Error> = sqlx::query_as(
        "INSERT INTO principals (org_id, id, kind, name, name_key, email, email_key, state) \
         VALUES ($1, $2, 'person', $3, $4, $5, $6, 'pending') \
         RETURNING version, to_char(created_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"')",
    )
    .bind(org_id)
    .bind(id)
    .bind(&name)
    .bind(krishiv_platform_types::names::name_key(&name))
    .bind(&email)
    .bind(&email_key)
    .fetch_one(&mut *conn)
    .await;
    match made {
        Ok((version, created_at)) => Ok(Ok(Person {
            id: PersonId::from_uuid(id),
            name,
            email,
            state: PersonState::Pending,
            needs_reset: false,
            version,
            created_at,
            last_sign_in_at: None,
            teams: Vec::new(),
            workspaces: Vec::new(),
        })),
        Err(e)
            if e.as_database_error()
                .is_some_and(|d| d.constraint() == Some(EMAIL_INDEX)) =>
        {
            Ok(Err(Refused::AddressTaken))
        }
        Err(e) => Err(e),
    }
}

/// Locks the person's row and answers its state and version.
async fn locked(
    conn: &mut PgConnection,
    org_id: Uuid,
    id: Uuid,
) -> Result<Option<(String, String, i64)>, sqlx::Error> {
    sqlx::query_as(
        "SELECT state, name, version FROM principals WHERE org_id = $1 AND id = $2 AND kind = 'person' \
         FOR NO KEY UPDATE",
    )
    .bind(org_id)
    .bind(id)
    .fetch_optional(&mut *conn)
    .await
}

/// Renames a person (a merge patch of [`PersonPatch`]) at the `If-Match` version; no field, or the same name, keeps
/// the version. The answer is the new name when a row was written.
///
/// # Errors
/// The database.
pub async fn rename(
    conn: &mut PgConnection,
    org_id: Uuid,
    id: Uuid,
    if_match: &IfMatch,
    patch: &PersonPatch,
) -> Result<Result<Option<String>, Refused>, sqlx::Error> {
    let name = match patch
        .name
        .as_deref()
        .map(|n| crate::setup::valid_name("name", n))
    {
        None => None,
        Some(Ok(name)) => Some(name),
        Some(Err(problem)) => {
            return Ok(Err(Refused::Invalid {
                field: "name",
                problem,
            }));
        }
    };
    let Some((_, current, version)) = locked(conn, org_id, id).await? else {
        return Ok(Err(Refused::NotFound));
    };
    if if_match
        .check(u64::try_from(version).unwrap_or_default())
        .is_err()
    {
        return Ok(Err(Refused::StaleVersion));
    }
    let Some(name) = name.filter(|name| *name != current) else {
        return Ok(Ok(None));
    };
    sqlx::query(
        "UPDATE principals SET name = $3, name_key = $4, version = version + 1 WHERE org_id = $1 AND id = $2",
    )
    .bind(org_id)
    .bind(id)
    .bind(&name)
    .bind(krishiv_platform_types::names::name_key(&name))
    .execute(&mut *conn)
    .await?;
    Ok(Ok(Some(name)))
}

/// Locks a `pending` person's row for a new invitation and answers their name; [`Refused::NotPending`] for another
/// state.
///
/// # Errors
/// The database.
pub async fn pending(
    conn: &mut PgConnection,
    org_id: Uuid,
    id: Uuid,
) -> Result<Result<String, Refused>, sqlx::Error> {
    Ok(match locked(conn, org_id, id).await? {
        None => Err(Refused::NotFound),
        Some((state, name, _)) if state == "pending" => Ok(name),
        Some(_) => Err(Refused::NotPending),
    })
}

/// Whether the person has been active before, so that a new invitation gives access to an account which was in use: a
/// full session of theirs was opened, or an admin reset their sign-in, which only an active person's can be.
///
/// # Errors
/// The database.
pub(crate) async fn was_active(
    conn: &mut PgConnection,
    org_id: Uuid,
    id: Uuid,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT p.last_sign_in_at IS NOT NULL OR EXISTS ( \
             SELECT 1 FROM invitations i \
             WHERE i.org_id = p.org_id AND i.principal_id = p.id AND i.kind = 'reset') \
         FROM principals p WHERE p.org_id = $1 AND p.id = $2",
    )
    .bind(org_id)
    .bind(id)
    .fetch_one(conn)
    .await
}

/// Locks an `active` person's row for a reset and answers their name; [`Refused::NotActive`] for another state (a
/// `pending` person is reinvited, a deactivated one reactivated first).
///
/// # Errors
/// The database.
pub async fn active(
    conn: &mut PgConnection,
    org_id: Uuid,
    id: Uuid,
) -> Result<Result<String, Refused>, sqlx::Error> {
    Ok(match locked(conn, org_id, id).await? {
        None => Err(Refused::NotFound),
        Some((state, name, _)) if state == "active" => Ok(name),
        Some(_) => Err(Refused::NotActive),
    })
}

/// The address of the person `id`; the caller holds their row ([`active`]).
///
/// # Errors
/// The database.
pub(crate) async fn address(
    conn: &mut PgConnection,
    org_id: Uuid,
    id: Uuid,
) -> Result<Option<String>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT email FROM principals WHERE org_id = $1 AND id = $2 AND kind = 'person'",
    )
    .bind(org_id)
    .bind(id)
    .fetch_one(conn)
    .await
}

/// The name of the person `id` in any state, read without a lock (`GET .../owned`, which must not wait behind a
/// running deactivate); [`Refused::NotFound`] for none.
///
/// # Errors
/// The database.
pub async fn named(
    conn: &mut PgConnection,
    org_id: Uuid,
    id: Uuid,
) -> Result<Result<String, Refused>, sqlx::Error> {
    let name: Option<String> = sqlx::query_scalar(
        "SELECT name FROM principals WHERE org_id = $1 AND id = $2 AND kind = 'person'",
    )
    .bind(org_id)
    .bind(id)
    .fetch_optional(&mut *conn)
    .await?;
    Ok(name.ok_or(Refused::NotFound))
}

/// Locks a person's row and answers their name, whatever their state.
///
/// # Errors
/// The database.
pub async fn any(
    conn: &mut PgConnection,
    org_id: Uuid,
    id: Uuid,
) -> Result<Result<String, Refused>, sqlx::Error> {
    Ok(locked(conn, org_id, id)
        .await?
        .map(|(_, name, _)| name)
        .ok_or(Refused::NotFound))
}

/// An admin's reset of a person's credentials (`:reset-credentials`): deletes every
/// credential (password, passkeys, one-time code, recovery codes), every session and sign-in step, every token
/// (personal ones too) and the person's `mcp_token_ids` in each workspace. The caller holds the row lock
/// ([`active`]) and makes the reset code in the same transaction. OIDC subjects stay: the provider owns them. Their
/// approved device requests not yet redeemed are denied (as [`crate::token::end_cli`] does), else a waiting CLI
/// would get a new token at its next poll after the reset. Every MCP client they allowed is signed out, its code and
/// refresh tokens with it ([`crate::mcp_sign_in::end_all`]); after the sessions, whose rows a consent being given holds.
///
/// # Errors
/// The database.
pub async fn reset(conn: &mut PgConnection, org_id: Uuid, id: Uuid) -> Result<(), sqlx::Error> {
    for &statement in &[
        // In id order, as a change of `sign_in.methods` locks the admins' rows; a plain `DELETE` could deadlock with it.
        "SELECT id FROM credentials WHERE org_id = $1 AND principal_id = $2 ORDER BY id FOR UPDATE",
        "DELETE FROM credentials WHERE org_id = $1 AND principal_id = $2",
        "DELETE FROM sessions WHERE org_id = $1 AND principal_id = $2",
        "DELETE FROM sign_in_steps WHERE org_id = $1 AND principal_id = $2",
        "DELETE FROM api_tokens WHERE org_id = $1 AND principal_id = $2",
        "UPDATE device_requests SET state = 'denied', decided_at = clock_timestamp() \
         WHERE org_id = $1 AND principal_id = $2 AND state = 'approved'",
    ] {
        sqlx::query(statement)
            .bind(org_id)
            .bind(id)
            .execute(&mut *conn)
            .await?;
    }
    crate::mcp_sign_in::end_all(conn, org_id, id).await?;
    crate::service_principal::in_each_workspace(
        conn,
        org_id,
        id,
        &["DELETE FROM mcp_token_ids WHERE org_id = $1 AND principal_id = $2"],
    )
    .await
}

/// An admin's reset of a lost second step (`:reset-second-step`): deletes the passkeys, the authenticator app and
/// the recovery codes, keeps the password, and ends every session, half-finished sign-in, approved device request
/// and MCP sign-in. API tokens stay. It closes any open enrolment window, so the password alone enrols nothing: the
/// reset code made in the same transaction does, together with the password. The caller holds the row lock.
///
/// # Errors
/// The database.
pub async fn reset_second_step(
    conn: &mut PgConnection,
    org_id: Uuid,
    id: Uuid,
) -> Result<(), sqlx::Error> {
    for &statement in &[
        "SELECT id FROM credentials WHERE org_id = $1 AND principal_id = $2 ORDER BY id FOR UPDATE",
        "DELETE FROM credentials WHERE org_id = $1 AND principal_id = $2 AND kind <> 'password'",
        "DELETE FROM sessions WHERE org_id = $1 AND principal_id = $2",
        "DELETE FROM sign_in_steps WHERE org_id = $1 AND principal_id = $2",
        "UPDATE device_requests SET state = 'denied', decided_at = clock_timestamp() \
         WHERE org_id = $1 AND principal_id = $2 AND state = 'approved'",
        "UPDATE principals SET enrol_until = NULL WHERE org_id = $1 AND id = $2",
    ] {
        sqlx::query(statement)
            .bind(org_id)
            .bind(id)
            .execute(&mut *conn)
            .await?;
    }
    crate::mcp_sign_in::end_all(conn, org_id, id).await
}

/// The objects `owner` owns in every live workspace of the organization (a deleted workspace is as the trash: its
/// objects keep their owner, and are listed and moved again once it is restored), each with its workspace, by workspace id, then
/// kind and id ([`owned::owned`] in each workspace, the setting put back after).
///
/// # Errors
/// The database.
pub async fn owned_objects(
    conn: &mut PgConnection,
    kinds: &[OwnedKind],
    org_id: Uuid,
    owner: Uuid,
) -> Result<Vec<(Uuid, Owned)>, sqlx::Error> {
    let mut found = Vec::new();
    if kinds.is_empty() {
        return Ok(found);
    }
    let saved = principal_state::workspace_setting(conn).await?;
    for workspace in principal_state::workspaces_by_state(conn, org_id, false).await? {
        principal_state::set_workspace(conn, &workspace.to_string()).await?;
        for object in owned::owned(conn, kinds, org_id, workspace, owner).await? {
            found.push((workspace, object));
        }
    }
    principal_state::set_workspace(conn, &saved).await?;
    Ok(found)
}

/// What a [`deactivate`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Deactivated {
    /// The person's name, for the record.
    pub name: String,
    /// Whether the state changed (`false` for a person who was deactivated already).
    pub changed: bool,
    /// What moved to the new owner; `None` without `reassign_to`.
    pub moved: Option<Moved>,
    /// The agents that were suspended because nobody answers for them now.
    pub suspended_agents: Vec<ServicePrincipalId>,
}

/// The objects a [`deactivate`] moved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Moved {
    /// The new owner.
    pub owner: Uuid,
    /// Whether the new owner is a service principal (else a person).
    pub service: bool,
    /// The objects, each with its workspace.
    pub objects: Vec<(Uuid, Owned)>,
}

/// The principal id and `principals.kind` a `reassign_to` text names, by its prefix; `None` for any other text.
fn parse_target(text: &str) -> Option<(Uuid, &'static str)> {
    if let Ok(id) = text.parse::<PersonId>() {
        Some((id.as_uuid(), "person"))
    } else if let Ok(id) = text.parse::<ServicePrincipalId>() {
        Some((id.as_uuid(), "service"))
    } else if let Ok(id) = text.parse::<TeamId>() {
        Some((id.as_uuid(), "team"))
    } else {
        None
    }
}

/// The principal `reassign_to` names, held `FOR SHARE` until the transaction ends so it stays active; the checks of
/// `:deactivate`, in the order the route documents them.
async fn new_owner(
    conn: &mut PgConnection,
    org_id: Uuid,
    person: Uuid,
    text: &str,
) -> Result<Result<(Uuid, bool), Refused>, sqlx::Error> {
    let Some((id, kind)) = parse_target(text) else {
        return Ok(Err(Refused::ReassignUnknown));
    };
    if id == person {
        return Ok(Err(Refused::ReassignSelf));
    }
    let row: Option<(String, String)> = sqlx::query_as(
        "SELECT kind, state FROM principals WHERE org_id = $1 AND id = $2 FOR SHARE",
    )
    .bind(org_id)
    .bind(id)
    .fetch_optional(&mut *conn)
    .await?;
    Ok(match row {
        // An id whose prefix is another kind's names no principal.
        Some((found, _)) if found != kind => Err(Refused::ReassignUnknown),
        None => Err(Refused::ReassignUnknown),
        Some((found, _)) if found == "team" => Err(Refused::ReassignKind),
        Some((_, state)) if state != "active" => Err(Refused::ReassignInactive),
        Some(_) => Ok((id, kind == "service")),
    })
}

/// Locks the organization's admin bindings (`FOR UPDATE`, in principal order, as `access`'s role change takes them).
/// That change goes on to the person's row, so a caller that needs both takes these first.
async fn lock_admin_bindings(conn: &mut PgConnection, org_id: Uuid) -> Result<(), sqlx::Error> {
    sqlx::query(
        "SELECT principal_id FROM org_role_bindings WHERE org_id = $1 AND role = 'org_admin' \
         ORDER BY principal_id FOR UPDATE",
    )
    .bind(org_id)
    .execute(conn)
    .await
    .map(|_| ())
}

/// Locks two principals for a change, in id order.
async fn lock_both(
    conn: &mut PgConnection,
    org_id: Uuid,
    one: Uuid,
    other: Uuid,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "SELECT id FROM principals WHERE org_id = $1 AND id IN ($2, $3) ORDER BY id FOR NO KEY UPDATE",
    )
    .bind(org_id)
    .bind(one)
    .bind(other)
    .execute(conn)
    .await
    .map(|_| ())
}

/// Whether `person` holds `org_admin`; the caller holds [`lock_admin_bindings`].
async fn is_admin(
    conn: &mut PgConnection,
    org_id: Uuid,
    person: Uuid,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM org_role_bindings \
                        WHERE org_id = $1 AND principal_id = $2 AND role = 'org_admin')",
    )
    .bind(org_id)
    .bind(person)
    .fetch_one(conn)
    .await
}

/// Whether `person` is an active organization admin, held so until the transaction ends: a role change or a
/// deactivation that committed first is seen, and one that comes later waits. The role is locked before the person,
/// as [`lock_admin_bindings`] says. With `other`, whom the caller goes on to change, both rows are locked for a
/// change and in id order, as [`deactivate`] locks its two: two admins who change each other wait and do not deadlock.
///
/// # Errors
/// The database.
pub(crate) async fn holds_admin(
    conn: &mut PgConnection,
    org_id: Uuid,
    person: Uuid,
    other: Option<Uuid>,
) -> Result<bool, sqlx::Error> {
    let bound: Option<i32> = sqlx::query_scalar(
        "SELECT 1 FROM org_role_bindings \
         WHERE org_id = $1 AND principal_id = $2 AND role = 'org_admin' FOR SHARE",
    )
    .bind(org_id)
    .bind(person)
    .fetch_optional(&mut *conn)
    .await?;
    if let Some(other) = other {
        lock_both(conn, org_id, person, other).await?;
    }
    let state: Option<String> = sqlx::query_scalar(
        "SELECT state FROM principals WHERE org_id = $1 AND id = $2 AND kind = 'person' FOR SHARE",
    )
    .bind(org_id)
    .bind(person)
    .fetch_optional(conn)
    .await?;
    Ok(bound.is_some() && state.as_deref() == Some("active"))
}

/// Whether deactivating `person` would leave the organization with no active admin. The caller holds
/// [`lock_admin_bindings`]; the bindings and states are read in statements of their own, so a deactivation or role
/// change that committed while the caller waited is seen.
async fn last_admin(
    conn: &mut PgConnection,
    org_id: Uuid,
    person: Uuid,
) -> Result<bool, sqlx::Error> {
    if !is_admin(conn, org_id, person).await? {
        return Ok(false);
    }
    let others: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM org_role_bindings b \
         JOIN principals p ON p.org_id = b.org_id AND p.id = b.principal_id \
         WHERE b.org_id = $1 AND b.role = 'org_admin' AND b.principal_id <> $2 AND p.state = 'active'",
    )
    .bind(org_id)
    .bind(person)
    .fetch_one(&mut *conn)
    .await?;
    Ok(others == 0)
}

/// The workspaces of `objects` the principal `member` is not a direct member of, in id order. Each member row found
/// is held `FOR SHARE` until the transaction ends, so a membership cannot end between this check and the commit.
async fn not_member(
    conn: &mut PgConnection,
    org_id: Uuid,
    member: Uuid,
    objects: &[(Uuid, Owned)],
) -> Result<Vec<Uuid>, sqlx::Error> {
    let mut workspaces: Vec<Uuid> = objects.iter().map(|(w, _)| *w).collect();
    workspaces.dedup();
    let saved = principal_state::workspace_setting(conn).await?;
    let mut missing = Vec::new();
    for workspace in workspaces {
        principal_state::set_workspace(conn, &workspace.to_string()).await?;
        let found: Option<i32> = sqlx::query_scalar(
            "SELECT 1 FROM workspace_members \
             WHERE org_id = $1 AND workspace_id = $2 AND principal_id = $3 FOR SHARE",
        )
        .bind(org_id)
        .bind(workspace)
        .bind(member)
        .fetch_optional(&mut *conn)
        .await?;
        if found.is_none() {
            missing.push(workspace);
        }
    }
    principal_state::set_workspace(conn, &saved).await?;
    Ok(missing)
}

/// Deactivates a person (`:deactivate`): their sessions,
/// waiting sign-ins, tokens, MCP clients' sign-ins and `mcp_token_ids` rows are deleted (a later reactivation brings
/// none of them back) and their live invitation voided, the state is
/// `deactivated` and `principal_state::announce` tells the decision cache, all in `tx`. With `reassign_to`, every
/// live object of `kinds` the person owns moves to that principal first; a target who is not a member of an owning
/// workspace refuses the whole call ([`Refused::ReassignNotMember`]) and nothing moves. A person who is deactivated
/// already is not changed again, but a `reassign_to` still moves what they own. `actor` is who did it. The agents
/// nobody answers for then are suspended (`agent::person_left`); reactivating the person does not resume them.
///
/// The admin bindings are locked first, as a role change takes them before the person's row
/// (`lock_admin_bindings`). With a `reassign_to` that parses, the person's row and the new owner's are then held
/// `FOR NO KEY UPDATE`, in id order in one statement, so two crossed reassigns (X to Y, Y to X) queue instead of
/// deadlocking: the second then reads its new owner `deactivated` ([`Refused::ReassignInactive`]). Then the rows of
/// the person's teams (`agent::lock_teams`) before anything is written, as a resume takes them. The person's
/// sessions, sign-ins and tokens are deleted before the owned objects are read, and the record lists what
/// [`owned::reassign`] moved (`RETURNING`), not what was read.
///
/// # Errors
/// A database refusal.
pub async fn deactivate(
    tx: &mut TenantTx,
    kinds: &[OwnedKind],
    org_id: Uuid,
    id: Uuid,
    actor: Uuid,
    reassign_to: Option<&str>,
) -> Result<Result<Deactivated, Refused>, StoreError> {
    lock_admin_bindings(tx, org_id).await?;
    if let Some((other, _)) = reassign_to.and_then(parse_target) {
        lock_both(tx, org_id, id, other).await?;
    }
    let Some((state, name, _)) = locked(tx, org_id, id).await? else {
        return Ok(Err(Refused::NotFound));
    };
    let target = match reassign_to {
        None => None,
        Some(text) => match new_owner(tx, org_id, id, text).await? {
            Ok(target) => Some(target),
            Err(refused) => return Ok(Err(refused)),
        },
    };
    let changed = state != "deactivated";
    if changed && last_admin(tx, org_id, id).await? {
        return Ok(Err(Refused::LastAdmin));
    }
    // The teams' rows before anything is written: a resume of a team's agent holds the team's row and then raises
    // the workspaces' versions, which this raises below.
    let teams = if changed {
        crate::agent::lock_teams(tx, org_id, id).await?
    } else {
        Vec::new()
    };
    if changed {
        for &statement in &[
            "DELETE FROM sessions WHERE org_id = $1 AND principal_id = $2",
            "DELETE FROM sign_in_steps WHERE org_id = $1 AND principal_id = $2",
            "DELETE FROM api_tokens WHERE org_id = $1 AND principal_id = $2",
        ] {
            sqlx::query(statement)
                .bind(org_id)
                .bind(id)
                .execute(&mut **tx)
                .await?;
        }
        crate::mcp_sign_in::end_all(tx, org_id, id).await?;
        crate::service_principal::in_each_workspace(
            tx,
            org_id,
            id,
            &["DELETE FROM mcp_token_ids WHERE org_id = $1 AND principal_id = $2"],
        )
        .await?;
    }
    let moved = match target {
        None => None,
        Some(target) => {
            let objects = owned_objects(tx, kinds, org_id, id).await?;
            let missing = not_member(tx, org_id, target.0, &objects).await?;
            if !missing.is_empty() {
                return Ok(Err(Refused::ReassignNotMember(missing)));
            }
            Some(Moved {
                owner: target.0,
                service: target.1,
                objects: move_all(tx, kinds, org_id, id, target.0, &objects).await?,
            })
        }
    };
    let mut suspended_agents = Vec::new();
    if changed {
        crate::invitation::void(tx, org_id, id).await?;
        set_state(tx, org_id, id, "deactivated").await?;
        principal_state::announce(tx, org_id, id, actor, Change::Deactivated).await?;
        suspended_agents = crate::agent::person_left(tx, org_id, id, &teams, actor).await?;
    }
    Ok(Ok(Deactivated {
        name,
        changed,
        moved,
        suspended_agents,
    }))
}

/// Moves every live object of `kinds` from `from` to `to`, in each workspace of `objects`; the answer is what moved,
/// each with its workspace.
async fn move_all(
    conn: &mut PgConnection,
    kinds: &[OwnedKind],
    org_id: Uuid,
    from: Uuid,
    to: Uuid,
    objects: &[(Uuid, Owned)],
) -> Result<Vec<(Uuid, Owned)>, sqlx::Error> {
    let mut workspaces: Vec<Uuid> = objects.iter().map(|(w, _)| *w).collect();
    workspaces.dedup();
    let saved = principal_state::workspace_setting(conn).await?;
    let mut moved = Vec::new();
    for workspace in workspaces {
        principal_state::set_workspace(conn, &workspace.to_string()).await?;
        for object in owned::reassign(conn, kinds, org_id, workspace, from, to).await? {
            moved.push((workspace, object));
        }
    }
    principal_state::set_workspace(conn, &saved).await?;
    Ok(moved)
}

/// Sets the person's state and raises the version.
async fn set_state(
    conn: &mut PgConnection,
    org_id: Uuid,
    id: Uuid,
    state: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE principals SET state = $3, version = version + 1 WHERE org_id = $1 AND id = $2",
    )
    .bind(org_id)
    .bind(id)
    .bind(state)
    .execute(&mut *conn)
    .await
    .map(|_| ())
}

/// Makes a deactivated person `active` again and tells the decision cache; the answer is their name and whether
/// the state changed (an active or pending person is answered as they are). Their deleted sessions and tokens stay
/// deleted, and their credentials are kept, so they sign in as before. A person who never accepted (no
/// `credentials` row and no `oidc_subjects` row: deactivated while `pending`, or reset and then deactivated) goes
/// back to `pending` instead: as `active` nobody could let them in (no reinvite, no OIDC bind, and under
/// `oidc_only` no reset), while as `pending` an admin reinvites them or their first OIDC sign-in binds them. An
/// address another person took while they were deactivated is [`Refused::AddressTaken`] (the one-address rule,
/// D 6).
///
/// A person who kept `org_admin` and would be `active` with no way to sign in under `sign_in.methods` is
/// [`Refused::NoWayIn`], as a new admin binding is. The locks are the ones that grant takes, in its order: the admin
/// bindings, then [`ways_in::lock_person`]'s, so neither misses the other or a change of the setting.
///
/// # Errors
/// A database refusal.
pub async fn reactivate(
    tx: &mut TenantTx,
    org_id: Uuid,
    id: Uuid,
    actor: Uuid,
) -> Result<Result<(String, bool), Refused>, StoreError> {
    lock_admin_bindings(tx, org_id).await?;
    ways_in::lock_person(tx, org_id, id).await?;
    let Some((state, name, _)) = locked(tx, org_id, id).await? else {
        return Ok(Err(Refused::NotFound));
    };
    if state != "deactivated" {
        return Ok(Ok((name, false)));
    }
    let (accepted,): (bool,) = sqlx::query_as(
        "SELECT EXISTS (SELECT 1 FROM credentials WHERE org_id = $1 AND principal_id = $2) \
             OR EXISTS (SELECT 1 FROM oidc_subjects WHERE org_id = $1 AND principal_id = $2)",
    )
    .bind(org_id)
    .bind(id)
    .fetch_one(&mut **tx)
    .await?;
    let (to, change) = if accepted {
        ("active", Change::Reactivated)
    } else {
        ("pending", Change::Pending)
    };
    match set_state(tx, org_id, id, to).await {
        Err(e)
            if e.as_database_error()
                .is_some_and(|d| d.constraint() == Some(EMAIL_INDEX)) =>
        {
            return Ok(Err(Refused::AddressTaken));
        }
        other => other?,
    }
    // After the state is set: `without` counts active people only, so one who is `pending` again passes.
    if is_admin(tx, org_id, id).await? {
        let methods = ways_in::methods(tx, org_id).await?;
        let without = ways_in::without(tx, org_id, &methods, Some(id)).await?;
        if let Some((id, name)) = without.into_iter().next() {
            return Ok(Err(Refused::NoWayIn(id, name)));
        }
    }
    principal_state::announce(tx, org_id, id, actor, change).await?;
    Ok(Ok((name, true)))
}
