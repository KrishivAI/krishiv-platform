// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Agents in the database: a principal of kind `agent` with an owner and a purpose, its client credentials, and its
//! admission to workspaces (`crate::agent_routes` serves them).
//!
//! - **Who answers for it.** The owner is a person, or a team and then every person in it. An agent owns nothing,
//!   not even what it makes.
//! - **Credentials.** At most two live ones, so one can replace the other; each ends, at the latest after the
//!   organization's `token.max_days` (90 without that setting). The secret is 32 random bytes, kept as its SHA-256.
//!   Deleting a credential stops new sign-ins; a token it already made lives on for its minutes. Suspending or
//!   deleting the agent ends those too. A transfer ends every credential and token: the owner before may know the
//!   secret.
//! - **Admission** is a `role_bindings` row with `viewer`. An admission starts from nothing: no limit and no grant
//!   from an earlier stay. Only its `leaves_at` stays while it is ahead, since a compute may still hold a token from
//!   then.
//! - **Leaving.** A compute may hold a token until it expires, so the agent's limits stay with `leaves_at`, and a
//!   deleted agent's row stays with `deleted_at`, until then. Every read here leaves a deleted agent out.
//! - **Ended tokens.** A suspension or a transfer deletes the ids of tokens that a compute may still hold. The agent
//!   can be resumed and suspended again before they end, so `leaves_at` remembers that time for an admitted agent
//!   too. The sweep clears it there once it has passed.
//!
//! **Locks.** The principal's row first, then each workspace's permission version in id order, as in
//! `principal_state`.

use jiff::Timestamp;
use krishiv_platform_agent::api::{
    Agent, AgentCredential, AgentOwner, AgentOwnerKind, AgentState, ChangeAgent, CreateAgent,
    NewCredential,
};
use krishiv_platform_agent::suspension::{ResumeRefused, Standing, held_by, may_resume};
use krishiv_platform_api::IfMatch;
use krishiv_platform_store::outbox::{self, NewEvent};
use krishiv_platform_store::{StoreError, TenantTx};
use krishiv_platform_types::names::name_key;
use krishiv_platform_types::{
    AgentCredentialId, PersonId, PlatformId as _, PrincipalKind, PrincipalRef, ServicePrincipalId,
    TeamId,
};
use sqlx::PgConnection;
use uuid::Uuid;

use crate::credential::CredentialError;
use crate::principal_state::{self, Change, set_workspace, workspace_setting, workspaces};

/// How many live credentials an agent has at most.
pub const MAX_LIVE_CREDENTIALS: i64 = 2;
/// Characters in a purpose, at most.
pub const MAX_PURPOSE_CHARS: usize = 500;
/// Characters in the stated software, at most.
pub const MAX_SOFTWARE_CHARS: usize = 200;
/// The longest reason of a suspension, in characters.
pub const MAX_REASON_CHARS: usize = 500;
/// A credential's longest life in days when `token.max_days` is not set: shorter than a service token's, since
/// replacing one needs no break.
pub const DEFAULT_MAX_DAYS: i32 = 90;
/// What a credential's secret starts with.
pub const SECRET_PREFIX: &str = "kags";

/// Why a change is refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Refused {
    /// No such agent, credential or admission.
    #[error("not found")]
    NotFound,
    /// The `If-Match` version is not the row's.
    #[error("the agent changed meanwhile")]
    StaleVersion,
    /// A live agent of the organization has the name.
    #[error("an agent named {0} exists")]
    NameTaken(String),
    /// Two credentials live already.
    #[error("the agent has {MAX_LIVE_CREDENTIALS} live credentials")]
    TooManyCredentials,
    /// The suspension stays: an organization admin's, or of an agent nobody answers for.
    #[error(transparent)]
    Resume(#[from] ResumeRefused),
    /// A field is not valid: its name and the problem.
    #[error("{field}: {problem}")]
    Invalid {
        /// The field.
        field: &'static str,
        /// What is wrong.
        problem: String,
    },
}

/// Why a statement did not give an answer.
#[derive(Debug, thiserror::Error)]
pub enum Failure {
    /// The store.
    #[error(transparent)]
    Store(#[from] StoreError),
    /// No random bytes.
    #[error(transparent)]
    Credential(#[from] CredentialError),
}

impl From<sqlx::Error> for Failure {
    fn from(error: sqlx::Error) -> Self {
        Self::Store(StoreError::from(error))
    }
}

/// A change's answer: refused, or done.
pub type Outcome<T> = Result<Result<T, Refused>, Failure>;

fn invalid(field: &'static str, problem: impl Into<String>) -> Refused {
    Refused::Invalid {
        field,
        problem: problem.into(),
    }
}

#[derive(sqlx::FromRow)]
struct Row {
    id: Uuid,
    name: String,
    owner_id: Uuid,
    owner_kind: String,
    owner_name: String,
    purpose: String,
    software: Option<String>,
    state: String,
    suspended_as: Option<String>,
    suspension_reason: Option<String>,
    tokens_end_at: Option<String>,
    created_at: String,
    version: i64,
}

#[derive(sqlx::FromRow)]
struct CredentialRow {
    id: Uuid,
    client_id: String,
    created_at: String,
    expires_at: String,
    last_used_at: Option<String>,
}

/// A time as RFC 3339 text in UTC, as a literal (`sqlx` takes a `'static` statement). Its texts sort as the times do.
macro_rules! time {
    ($column:literal) => {
        concat!(
            "to_char(",
            $column,
            " AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"')"
        )
    };
}

/// Every live agent as a [`Row`], of organization `$1`.
macro_rules! agents {
    () => {
        concat!(
            "SELECT a.id, p.name, a.owner_id, o.kind AS owner_kind, o.name AS owner_name, a.purpose, a.software, \
                    p.state, s.suspended_as, s.reason AS suspension_reason, ",
            time!("s.tokens_end_at"),
            " AS tokens_end_at, ",
            time!("a.created_at"),
            " AS created_at, a.version \
             FROM agents a \
             JOIN principals p ON p.org_id = a.org_id AND p.id = a.id AND p.kind = 'agent' \
             JOIN principals o ON o.org_id = a.org_id AND o.id = a.owner_id \
             LEFT JOIN agent_suspensions s \
               ON s.org_id = a.org_id AND s.agent_id = a.id AND s.resumed_at IS NULL \
             WHERE a.org_id = $1 AND a.deleted_at IS NULL "
        )
    };
}

/// Whether the person `$2` answers for agent `a`.
macro_rules! answers_for {
    () => {
        "EXISTS (SELECT 1 FROM principals me WHERE me.org_id = a.org_id AND me.id = $2 AND me.kind = 'person' \
                 AND (a.owner_id = me.id OR EXISTS (SELECT 1 FROM team_members m WHERE m.org_id = a.org_id \
                      AND m.team_id = a.owner_id AND m.principal_id = me.id)))"
    };
}

fn at(text: &str) -> Result<Timestamp, StoreError> {
    text.parse()
        .map_err(|e| StoreError::Refused(format!("a time of an agent does not parse: {e}")))
}

fn standing_of(word: &str) -> Standing {
    // A word this version does not know counts as the stronger one.
    if word == "owner" {
        Standing::Owner
    } else {
        Standing::OrgAdmin
    }
}

fn agent(row: Row) -> Result<Agent, StoreError> {
    let owner = if row.owner_kind == "team" {
        PrincipalRef {
            kind: PrincipalKind::Team,
            id: TeamId::from_uuid(row.owner_id).to_string(),
            name: Some(row.owner_name),
        }
    } else {
        PrincipalRef {
            kind: PrincipalKind::Person,
            id: PersonId::from_uuid(row.owner_id).to_string(),
            name: Some(row.owner_name),
        }
    };
    let suspended = row.state != "active";
    Ok(Agent {
        id: ServicePrincipalId::from_uuid(row.id),
        name: row.name,
        owner,
        purpose: row.purpose,
        software: row.software,
        state: if suspended {
            AgentState::Suspended
        } else {
            AgentState::Active
        },
        suspended_as: row.suspended_as.as_deref().map(standing_of),
        suspension_reason: row.suspension_reason,
        tokens_end_at: row.tokens_end_at.as_deref().map(at).transpose()?,
        created_at: at(&row.created_at)?,
        version: row.version,
    })
}

fn credential(row: &CredentialRow) -> Result<AgentCredential, StoreError> {
    Ok(AgentCredential {
        id: AgentCredentialId::from_uuid(row.id),
        client_id: row.client_id.clone(),
        created_at: at(&row.created_at)?,
        expires_at: at(&row.expires_at)?,
        last_used_at: row.last_used_at.as_deref().map(at).transpose()?,
    })
}

fn page(mut rows: Vec<Row>, size: u32) -> Result<(Vec<Agent>, bool), StoreError> {
    let size = usize::try_from(size).unwrap_or(usize::MAX);
    let more = rows.len() > size;
    rows.truncate(size);
    let agents = rows.into_iter().map(agent).collect::<Result<_, _>>()?;
    Ok((agents, more))
}

/// Whether `principal` is an organization admin.
///
/// # Errors
/// The database.
pub async fn is_org_admin(
    conn: &mut PgConnection,
    org_id: Uuid,
    principal: Uuid,
) -> Result<bool, StoreError> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM org_role_bindings \
                        WHERE org_id = $1 AND principal_id = $2 AND role = 'org_admin')",
    )
    .bind(org_id)
    .bind(principal)
    .fetch_one(&mut *conn)
    .await?)
}

/// As whom `principal` may act on the agent; `None` when it may not, and for no such agent.
///
/// # Errors
/// The database.
pub async fn standing(
    conn: &mut PgConnection,
    org_id: Uuid,
    principal: Uuid,
    id: ServicePrincipalId,
) -> Result<Option<Standing>, StoreError> {
    let owner: Option<bool> = sqlx::query_scalar(concat!(
        "SELECT ",
        answers_for!(),
        " FROM agents a WHERE a.org_id = $1 AND a.id = $3 AND a.deleted_at IS NULL"
    ))
    .bind(org_id)
    .bind(principal)
    .bind(id.as_uuid())
    .fetch_optional(&mut *conn)
    .await?;
    let Some(owner) = owner else {
        return Ok(None);
    };
    if is_org_admin(conn, org_id, principal).await? {
        return Ok(Some(Standing::OrgAdmin));
    }
    Ok(owner.then_some(Standing::Owner))
}

/// One page of the organization's agents by name key, then id, after `after`; with `answered_by`, those that person
/// answers for. The second value is whether more follow. `size` is at least 1 (the handler's `PageSize`).
///
/// # Errors
/// The database.
pub async fn list(
    conn: &mut PgConnection,
    org_id: Uuid,
    answered_by: Option<Uuid>,
    after: Option<(&str, Uuid)>,
    size: u32,
) -> Result<(Vec<Agent>, bool), StoreError> {
    let rows: Vec<Row> = sqlx::query_as(concat!(
        agents!(),
        "AND ($2::uuid IS NULL OR ",
        answers_for!(),
        ") AND ($3::text IS NULL OR (a.name_key, a.id) > ($3, $4)) ORDER BY a.name_key, a.id LIMIT $5"
    ))
    .bind(org_id)
    .bind(answered_by)
    .bind(after.map(|(key, _)| key))
    .bind(after.map(|(_, id)| id))
    .bind(i64::from(size) + 1)
    .fetch_all(&mut *conn)
    .await?;
    page(rows, size)
}

/// One page of the agents admitted to `workspace`, the transaction's own, as [`list`].
///
/// # Errors
/// The database.
pub async fn list_admitted(
    conn: &mut PgConnection,
    org_id: Uuid,
    workspace: Uuid,
    after: Option<(&str, Uuid)>,
    size: u32,
) -> Result<(Vec<Agent>, bool), StoreError> {
    let rows: Vec<Row> = sqlx::query_as(concat!(
        agents!(),
        "AND EXISTS (SELECT 1 FROM role_bindings b WHERE b.org_id = a.org_id AND b.workspace_id = $2 \
                     AND b.principal_id = a.id) \
         AND ($3::text IS NULL OR (a.name_key, a.id) > ($3, $4)) ORDER BY a.name_key, a.id LIMIT $5"
    ))
    .bind(org_id)
    .bind(workspace)
    .bind(after.map(|(key, _)| key))
    .bind(after.map(|(_, id)| id))
    .bind(i64::from(size) + 1)
    .fetch_all(&mut *conn)
    .await?;
    page(rows, size)
}

/// One live agent.
///
/// # Errors
/// The database.
pub async fn get(
    conn: &mut PgConnection,
    org_id: Uuid,
    id: ServicePrincipalId,
) -> Result<Option<Agent>, StoreError> {
    let row: Option<Row> = sqlx::query_as(concat!(agents!(), "AND a.id = $2"))
        .bind(org_id)
        .bind(id.as_uuid())
        .fetch_optional(&mut *conn)
        .await?;
    row.map(agent).transpose()
}

/// The live agent with its principal's row locked until the transaction ends.
pub(crate) async fn locked(
    conn: &mut PgConnection,
    org_id: Uuid,
    id: ServicePrincipalId,
) -> Result<Option<Agent>, StoreError> {
    sqlx::query("SELECT 1 FROM principals WHERE org_id = $1 AND id = $2 AND kind = 'agent' FOR NO KEY UPDATE")
        .bind(org_id)
        .bind(id.as_uuid())
        .execute(&mut *conn)
        .await?;
    get(conn, org_id, id).await
}

fn stale(agent: &Agent, if_match: &IfMatch) -> bool {
    if_match
        .check(u64::try_from(agent.version).unwrap_or_default())
        .is_err()
}

/// One line of 1 to `max` characters, trimmed.
fn line(field: &'static str, text: &str, max: usize) -> Result<String, Refused> {
    let text = text.trim();
    let chars = text.chars().count();
    if chars == 0 || chars > max {
        return Err(invalid(field, format!("Must be 1 to {max} characters.")));
    }
    if text.chars().any(char::is_control) {
        return Err(invalid(
            field,
            "Must be one line, with no control characters.",
        ));
    }
    Ok(text.to_owned())
}

/// One line that may be left out; an empty one is none.
fn optional_line(
    field: &'static str,
    text: Option<&str>,
    max: usize,
) -> Result<Option<String>, Refused> {
    match text {
        Some(text) if !text.trim().is_empty() => line(field, text, max).map(Some),
        _ => Ok(None),
    }
}

/// The stated software; an empty one is none.
fn software(text: Option<&str>) -> Result<Option<String>, Refused> {
    optional_line("software", text, MAX_SOFTWARE_CHARS)
}

/// The owner's id: an active person or a team of the organization. Its row is kept as it is until the transaction
/// ends, so a person who is deactivated meanwhile is seen here, or their deactivation sees this agent.
async fn owner(
    conn: &mut PgConnection,
    org_id: Uuid,
    owner: &AgentOwner,
) -> Result<Result<Uuid, Refused>, StoreError> {
    let id = match owner.kind {
        AgentOwnerKind::Person => owner.id.parse::<PersonId>().ok().map(|id| id.as_uuid()),
        AgentOwnerKind::Team => owner.id.parse::<TeamId>().ok().map(|id| id.as_uuid()),
    };
    let found: Option<Uuid> = sqlx::query_scalar(
        "SELECT id FROM principals WHERE org_id = $1 AND id = $2 AND kind = $3 AND state = 'active' FOR SHARE",
    )
    .bind(org_id)
    .bind(id)
    .bind(owner.kind.as_str())
    .fetch_optional(&mut *conn)
    .await?;
    Ok(found.ok_or_else(|| {
        invalid(
            "owner",
            "Must be an active person or a team of the organization.",
        )
    }))
}

fn gone() -> StoreError {
    StoreError::Refused("the agent's row is gone within its own transaction".to_owned())
}

/// Makes an agent, active, with no credential and in no workspace. `by` is who made it.
///
/// # Errors
/// The database.
pub async fn create(
    conn: &mut PgConnection,
    org_id: Uuid,
    by: Uuid,
    new: &CreateAgent,
) -> Outcome<Agent> {
    let checked = crate::setup::valid_name("name", &new.name)
        .map_err(|problem| invalid("name", problem))
        .and_then(|name| {
            Ok((
                name,
                line("purpose", &new.purpose, MAX_PURPOSE_CHARS)?,
                software(new.software.as_deref())?,
            ))
        });
    let (name, purpose, software) = match checked {
        Ok(checked) => checked,
        Err(refused) => return Ok(Err(refused)),
    };
    let owner_id = match owner(conn, org_id, &new.owner).await? {
        Ok(id) => id,
        Err(refused) => return Ok(Err(refused)),
    };
    let id = ServicePrincipalId::from_uuid(Uuid::new_v4());
    sqlx::query("INSERT INTO principals (org_id, id, kind, name, name_key) VALUES ($1, $2, 'agent', $3, $4)")
        .bind(org_id)
        .bind(id.as_uuid())
        .bind(&name)
        .bind(name_key(&name))
        .execute(&mut *conn)
        .await?;
    // A refused name leaves the principal's row to the caller's rollback.
    let made = sqlx::query(
        "INSERT INTO agents (org_id, id, name_key, owner_id, purpose, software, created_by) \
         VALUES ($1, $2, $3, $4, $5, $6, $7) \
         ON CONFLICT (org_id, name_key) WHERE deleted_at IS NULL DO NOTHING",
    )
    .bind(org_id)
    .bind(id.as_uuid())
    .bind(name_key(&name))
    .bind(owner_id)
    .bind(&purpose)
    .bind(&software)
    .bind(by)
    .execute(&mut *conn)
    .await?
    .rows_affected();
    if made == 0 {
        return Ok(Err(Refused::NameTaken(name)));
    }
    Ok(Ok(get(conn, org_id, id).await?.ok_or_else(gone)?))
}

/// Changes the purpose and the stated software; what is absent stays. The second value is whether a row was written.
///
/// # Errors
/// The database.
pub async fn update(
    conn: &mut PgConnection,
    org_id: Uuid,
    id: ServicePrincipalId,
    change: &ChangeAgent,
    if_match: &IfMatch,
) -> Outcome<(Agent, bool)> {
    let Some(current) = locked(conn, org_id, id).await? else {
        return Ok(Err(Refused::NotFound));
    };
    if stale(&current, if_match) {
        return Ok(Err(Refused::StaleVersion));
    }
    let wanted = change
        .purpose
        .as_deref()
        .map_or_else(
            || Ok(current.purpose.clone()),
            |text| line("purpose", text, MAX_PURPOSE_CHARS),
        )
        .and_then(|purpose| {
            let software = match change.software.as_deref() {
                None => current.software.clone(),
                stated => software(stated)?,
            };
            Ok((purpose, software))
        });
    let (purpose, software) = match wanted {
        Ok(wanted) => wanted,
        Err(refused) => return Ok(Err(refused)),
    };
    if purpose == current.purpose && software == current.software {
        return Ok(Ok((current, false)));
    }
    sqlx::query(
        "UPDATE agents SET purpose = $3, software = $4, updated_at = now(), version = version + 1 \
         WHERE org_id = $1 AND id = $2",
    )
    .bind(org_id)
    .bind(id.as_uuid())
    .bind(&purpose)
    .bind(&software)
    .execute(&mut *conn)
    .await?;
    Ok(Ok((get(conn, org_id, id).await?.ok_or_else(gone)?, true)))
}

/// Gives the agent another owner and ends every credential and token it has; a suspended agent stays suspended. The
/// second value is whether a row was written: the owner it has already changes and ends nothing.
///
/// # Errors
/// The database.
pub async fn transfer(
    tx: &mut TenantTx,
    org_id: Uuid,
    id: ServicePrincipalId,
    by: Uuid,
    to: &AgentOwner,
) -> Outcome<(Agent, bool)> {
    // The owner's row before the agent's, as a deactivation takes them.
    let owner = owner(tx, org_id, to).await?;
    let Some(current) = locked(tx, org_id, id).await? else {
        return Ok(Err(Refused::NotFound));
    };
    let owner_id = match owner {
        Ok(id) => id,
        Err(refused) => return Ok(Err(refused)),
    };
    let wrote = sqlx::query(
        "UPDATE agents SET owner_id = $3, updated_at = now(), version = version + 1 \
         WHERE org_id = $1 AND id = $2 AND owner_id <> $3",
    )
    .bind(org_id)
    .bind(id.as_uuid())
    .bind(owner_id)
    .execute(&mut **tx)
    .await?
    .rows_affected()
        > 0;
    if !wrote {
        return Ok(Ok((current, false)));
    }
    sqlx::query(
        "UPDATE agent_credentials SET revoked_at = now() WHERE org_id = $1 AND agent_id = $2 AND revoked_at IS NULL",
    )
    .bind(org_id)
    .bind(id.as_uuid())
    .execute(&mut **tx)
    .await?;
    let saved = workspace_setting(tx).await?;
    for workspace in workspaces(tx, org_id).await? {
        set_workspace(tx, &workspace.to_string()).await?;
        end_tokens(tx, org_id, workspace, id.as_uuid(), by).await?;
    }
    set_workspace(tx, &saved).await?;
    Ok(Ok((get(tx, org_id, id).await?.ok_or_else(gone)?, true)))
}

/// Suspends the agent, whose row the caller has locked and read as `current`: its principal is deactivated, the ids
/// of its tokens are deleted in every workspace, and the open suspension is made, or taken over by the stronger
/// [`Standing`]. A later reason replaces an earlier one; none keeps it. Returns when the last of its tokens ends.
async fn suspend(
    tx: &mut TenantTx,
    org_id: Uuid,
    current: &Agent,
    by: Uuid,
    standing: Standing,
    (cause, reason): (&str, Option<&str>),
) -> Result<String, StoreError> {
    let id = current.id.as_uuid();
    if current.state == AgentState::Active {
        sqlx::query(
            "UPDATE principals SET state = 'deactivated', version = version + 1 WHERE org_id = $1 AND id = $2",
        )
        .bind(org_id)
        .bind(id)
        .execute(&mut **tx)
        .await?;
        principal_state::announce(tx, org_id, id, by, Change::Deactivated).await?;
    }
    let mut ends: String = sqlx::query_scalar(concat!("SELECT ", time!("clock_timestamp()")))
        .fetch_one(&mut **tx)
        .await?;
    let saved = workspace_setting(tx).await?;
    for workspace in workspaces(tx, org_id).await? {
        set_workspace(tx, &workspace.to_string()).await?;
        ends = ends.max(end_tokens(tx, org_id, workspace, id, by).await?);
    }
    set_workspace(tx, &saved).await?;
    sqlx::query_scalar(concat!(
        "INSERT INTO agent_suspensions AS s \
             (org_id, id, agent_id, cause, suspended_as, suspended_by, tokens_end_at, reason) \
         VALUES ($1, $2, $3, $4, $5, $6, $7::timestamptz, $8) \
         ON CONFLICT (org_id, agent_id) WHERE resumed_at IS NULL \
         DO UPDATE SET suspended_as = excluded.suspended_as, \
                       suspended_by = CASE WHEN excluded.suspended_as = s.suspended_as THEN s.suspended_by \
                                           ELSE excluded.suspended_by END, \
                       reason = coalesce(excluded.reason, s.reason), \
                       tokens_end_at = greatest(s.tokens_end_at, excluded.tokens_end_at) \
         RETURNING ",
        time!("tokens_end_at")
    ))
    .bind(org_id)
    .bind(Uuid::new_v4())
    .bind(id)
    .bind(cause)
    .bind(held_by(current.suspended_as, standing).as_str())
    .bind(by)
    .bind(&ends)
    .bind(reason)
    .fetch_one(&mut **tx)
    .await
    .map_err(StoreError::from)
}

/// Raises the agent's version and reads it again.
async fn changed(
    conn: &mut PgConnection,
    org_id: Uuid,
    id: ServicePrincipalId,
) -> Result<Agent, StoreError> {
    sqlx::query(
        "UPDATE agents SET updated_at = now(), version = version + 1 WHERE org_id = $1 AND id = $2",
    )
    .bind(org_id)
    .bind(id.as_uuid())
    .execute(&mut *conn)
    .await?;
    get(conn, org_id, id).await?.ok_or_else(gone)
}

/// Suspends the agent on request. The second value is whether a row was written: an agent that is suspended already
/// stays as it is, unless an organization admin takes over its owner's suspension.
///
/// # Errors
/// The database.
pub async fn suspend_on_request(
    tx: &mut TenantTx,
    org_id: Uuid,
    id: ServicePrincipalId,
    by: Uuid,
    standing: Standing,
    reason: Option<&str>,
) -> Outcome<(Agent, bool)> {
    let reason = match optional_line("reason", reason, MAX_REASON_CHARS) {
        Ok(reason) => reason,
        Err(refused) => return Ok(Err(refused)),
    };
    let Some(current) = locked(tx, org_id, id).await? else {
        return Ok(Err(Refused::NotFound));
    };
    if current.state == AgentState::Suspended
        && held_by(current.suspended_as, standing) == current.suspended_as.unwrap_or(standing)
    {
        return Ok(Ok((current, false)));
    }
    suspend(
        tx,
        org_id,
        &current,
        by,
        standing,
        ("request", reason.as_deref()),
    )
    .await?;
    Ok(Ok((changed(tx, org_id, id).await?, true)))
}

/// Suspends the active agents of `owners` because nobody answers for them now (`cause`), in id order, and returns
/// them. An agent that is suspended already stays as it is. The caller holds the owners' rows, so none of them gets
/// another agent before the transaction ends.
async fn owners_left(
    tx: &mut TenantTx,
    org_id: Uuid,
    owners: &[Uuid],
    by: Uuid,
    cause: &str,
) -> Result<Vec<ServicePrincipalId>, StoreError> {
    let owned: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM agents WHERE org_id = $1 AND owner_id = ANY($2) AND deleted_at IS NULL ORDER BY id",
    )
    .bind(org_id)
    .bind(owners)
    .fetch_all(&mut **tx)
    .await?;
    let mut suspended = Vec::new();
    for id in owned.into_iter().map(ServicePrincipalId::from_uuid) {
        // Read again under its lock: it may have been transferred, suspended or deleted since.
        let Some(current) = locked(tx, org_id, id).await? else {
            continue;
        };
        if current.state != AgentState::Active || !owned_by(tx, org_id, id, owners).await? {
            continue;
        }
        suspend(tx, org_id, &current, by, Standing::Owner, (cause, None)).await?;
        changed(tx, org_id, id).await?;
        suspended.push(id);
    }
    Ok(suspended)
}

async fn owned_by(
    conn: &mut PgConnection,
    org_id: Uuid,
    id: ServicePrincipalId,
    owners: &[Uuid],
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM agents WHERE org_id = $1 AND id = $2 AND owner_id = ANY($3))",
    )
    .bind(org_id)
    .bind(id.as_uuid())
    .bind(owners)
    .fetch_one(&mut *conn)
    .await
}

/// Locks the rows of the teams the person `id` is in, in id order, and returns their ids for [`person_left`]. A
/// deactivation takes them before it writes anything else, so two people who leave a team at once do not each count
/// the other, and before the workspaces' permission versions, as a [`resume`] takes an owning team's row first.
///
/// # Errors
/// The database.
pub(crate) async fn lock_teams(
    tx: &mut TenantTx,
    org_id: Uuid,
    id: Uuid,
) -> Result<Vec<Uuid>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT id FROM principals WHERE org_id = $1 AND kind = 'team' \
         AND id IN (SELECT team_id FROM team_members WHERE org_id = $1 AND principal_id = $2) \
         ORDER BY id FOR NO KEY UPDATE",
    )
    .bind(org_id)
    .bind(id)
    .fetch_all(&mut **tx)
    .await
}

/// Suspends the agents nobody answers for once the person `id` is deactivated: their own, and those of `teams` (their
/// teams, held by [`lock_teams`]) that have no other active person. The caller holds the person's row and has set
/// their state.
pub(crate) async fn person_left(
    tx: &mut TenantTx,
    org_id: Uuid,
    id: Uuid,
    teams: &[Uuid],
    by: Uuid,
) -> Result<Vec<ServicePrincipalId>, StoreError> {
    let mut suspended = owners_left(tx, org_id, &[id], by, "owner_deactivated").await?;
    suspended.extend(teams_left(tx, org_id, teams, by).await?);
    Ok(suspended)
}

/// Suspends the agents of those of `teams` that have no active person in them. The caller holds the teams' rows.
pub(crate) async fn teams_left(
    tx: &mut TenantTx,
    org_id: Uuid,
    teams: &[Uuid],
    by: Uuid,
) -> Result<Vec<ServicePrincipalId>, StoreError> {
    let empty: Vec<Uuid> = sqlx::query_scalar(
        "SELECT t.id FROM unnest($2::uuid[]) AS t(id) WHERE NOT EXISTS ( \
             SELECT 1 FROM team_members m \
             JOIN principals p ON p.org_id = m.org_id AND p.id = m.principal_id \
             WHERE m.org_id = $1 AND m.team_id = t.id AND p.kind = 'person' AND p.state = 'active') \
         ORDER BY t.id",
    )
    .bind(org_id)
    .bind(teams)
    .fetch_all(&mut **tx)
    .await?;
    if empty.is_empty() {
        return Ok(Vec::new());
    }
    owners_left(tx, org_id, &empty, by, "team_empty").await
}

/// The most agents the record of a change that suspended them names; `suspended_count` has them all.
const SUSPENDED_NAMED: usize = 100;

/// The count and the first ids of the agents a change suspended, for its record; `None` when it suspended none.
pub(crate) fn suspended_details(agents: &[ServicePrincipalId]) -> Option<(String, String)> {
    let ids: Vec<String> = agents
        .iter()
        .take(SUSPENDED_NAMED)
        .map(ToString::to_string)
        .collect();
    (!ids.is_empty()).then(|| (agents.len().to_string(), ids.join(",")))
}

/// Whether somebody answers for the agent: its owner is an active person, or a team with an active person in it. The
/// owner's row is kept as it is until the transaction ends.
async fn owner_answers(
    conn: &mut PgConnection,
    org_id: Uuid,
    id: ServicePrincipalId,
) -> Result<bool, StoreError> {
    let answers: Option<bool> = sqlx::query_scalar(
        "SELECT CASE WHEN o.kind = 'person' THEN o.state = 'active' ELSE EXISTS ( \
                    SELECT 1 FROM team_members m \
                    JOIN principals p ON p.org_id = m.org_id AND p.id = m.principal_id \
                    WHERE m.org_id = o.org_id AND m.team_id = o.id AND p.kind = 'person' AND p.state = 'active') END \
         FROM principals o \
         WHERE o.org_id = $1 AND o.id = (SELECT owner_id FROM agents WHERE org_id = $1 AND id = $2) FOR SHARE OF o",
    )
    .bind(org_id)
    .bind(id.as_uuid())
    .fetch_optional(&mut *conn)
    .await?;
    Ok(answers.unwrap_or(false))
}

/// Ends the agent's suspension, as the standing `by` has once the agent's row is locked (a transfer that commits first
/// has taken the old owner's away). The second value is whether a row was written: an active agent stays as it is; the
/// third, that standing. The tokens it had before stay ended.
///
/// # Errors
/// The database.
pub async fn resume(
    tx: &mut TenantTx,
    org_id: Uuid,
    id: ServicePrincipalId,
    by: Uuid,
) -> Outcome<(Agent, bool, Standing)> {
    // The owner's row before the agent's, as a deactivation takes them; read again below, under both locks.
    owner_answers(tx, org_id, id).await?;
    let Some(current) = locked(tx, org_id, id).await? else {
        return Ok(Err(Refused::NotFound));
    };
    let Some(standing) = standing(tx, org_id, by, id).await? else {
        return Ok(Err(Refused::NotFound));
    };
    if current.state == AgentState::Active {
        return Ok(Ok((current, false, standing)));
    }
    let held = current.suspended_as.unwrap_or(Standing::OrgAdmin);
    if let Err(refused) = may_resume(held, standing, owner_answers(tx, org_id, id).await?) {
        return Ok(Err(refused.into()));
    }
    sqlx::query(
        "UPDATE agent_suspensions SET resumed_at = now(), resumed_by = $3 \
         WHERE org_id = $1 AND agent_id = $2 AND resumed_at IS NULL",
    )
    .bind(org_id)
    .bind(id.as_uuid())
    .bind(by)
    .execute(&mut **tx)
    .await?;
    sqlx::query(
        "UPDATE principals SET state = 'active', version = version + 1 WHERE org_id = $1 AND id = $2",
    )
    .bind(org_id)
    .bind(id.as_uuid())
    .execute(&mut **tx)
    .await?;
    principal_state::announce(tx, org_id, id.as_uuid(), by, Change::Reactivated).await?;
    Ok(Ok((changed(tx, org_id, id).await?, true, standing)))
}

/// Deletes the ids of the agent's tokens in `workspace`, the transaction's, so the platform takes none of them.
/// Returns when the last one ends for a compute that already holds it, counting those ended before: now when there is
/// none. `leaves_at` keeps that time for the next call, in a row `by` set if the agent had none.
async fn end_tokens(
    conn: &mut PgConnection,
    org_id: Uuid,
    workspace: Uuid,
    agent: Uuid,
    by: Uuid,
) -> Result<String, sqlx::Error> {
    sqlx::query_scalar(concat!(
        "WITH gone AS (DELETE FROM mcp_token_ids \
                       WHERE org_id = $1 AND workspace_id = $2 AND principal_id = $3 RETURNING expires_at), \
              ends AS (SELECT greatest(clock_timestamp(), max(expires_at), \
                                       (SELECT leaves_at FROM agent_workspace_limits \
                                        WHERE org_id = $1 AND workspace_id = $2 AND agent_id = $3)) AS at \
                       FROM gone), \
              kept AS (INSERT INTO agent_workspace_limits AS l \
                           (org_id, workspace_id, agent_id, leaves_at, set_by) \
                       SELECT $1, $2, $3, at, $4 FROM ends WHERE at > clock_timestamp() \
                       ON CONFLICT (org_id, workspace_id, agent_id) \
                       DO UPDATE SET leaves_at = excluded.leaves_at) \
         SELECT ",
        time!("at"),
        " FROM ends"
    ))
    .bind(org_id)
    .bind(workspace)
    .bind(agent)
    .bind(by)
    .fetch_one(&mut *conn)
    .await
}

/// Takes the agent out of `workspace`, the transaction's: its roles and grants go, and its limits leave at `ends`.
/// Returns whether it was admitted. The caller holds the workspace's permission version.
async fn leave(
    conn: &mut PgConnection,
    org_id: Uuid,
    workspace: Uuid,
    agent: Uuid,
    by: Uuid,
    ends: &str,
) -> Result<bool, sqlx::Error> {
    let left = sqlx::query(
        "WITH gone AS (DELETE FROM role_bindings \
                       WHERE org_id = $1 AND workspace_id = $2 AND principal_id = $3 RETURNING 1) \
         INSERT INTO agent_workspace_limits AS l (org_id, workspace_id, agent_id, leaves_at, set_by) \
         SELECT $1, $2, $3, $5::timestamptz, $4 WHERE EXISTS (SELECT 1 FROM gone) \
         ON CONFLICT (org_id, workspace_id, agent_id) \
         DO UPDATE SET leaves_at = excluded.leaves_at, set_by = excluded.set_by, updated_at = now(), \
                       version = l.version + 1",
    )
    .bind(org_id)
    .bind(workspace)
    .bind(agent)
    .bind(by)
    .bind(ends)
    .execute(&mut *conn)
    .await?
    .rows_affected();
    sqlx::query(principal_state::GRANTS_DELETE)
        .bind(org_id)
        .bind(agent)
        .execute(&mut *conn)
        .await?;
    Ok(left > 0)
}

/// Deletes the agent at the `If-Match` version: suspended as by an organization admin, its credentials revoked, out
/// of every workspace, its name free. The answer is the agent as it was.
///
/// # Errors
/// The database.
pub async fn delete(
    tx: &mut TenantTx,
    org_id: Uuid,
    id: ServicePrincipalId,
    if_match: &IfMatch,
    by: Uuid,
) -> Outcome<Agent> {
    let Some(current) = locked(tx, org_id, id).await? else {
        return Ok(Err(Refused::NotFound));
    };
    if stale(&current, if_match) {
        return Ok(Err(Refused::StaleVersion));
    }
    // An agent that was suspended already has had its event, and loses its roles only now.
    if current.state == AgentState::Suspended {
        principal_state::raise_versions(tx, org_id).await?;
    }
    let ends = suspend(
        tx,
        org_id,
        &current,
        by,
        Standing::OrgAdmin,
        ("request", None),
    )
    .await?;
    let saved = workspace_setting(tx).await?;
    for workspace in workspaces(tx, org_id).await? {
        set_workspace(tx, &workspace.to_string()).await?;
        leave(tx, org_id, workspace, id.as_uuid(), by, &ends).await?;
    }
    set_workspace(tx, &saved).await?;
    for statement in [
        "DELETE FROM org_grants WHERE org_id = $1 AND grantee_id = $2",
        "UPDATE agent_credentials SET revoked_at = now() WHERE org_id = $1 AND agent_id = $2 AND revoked_at IS NULL",
        "UPDATE agents SET deleted_at = now(), updated_at = now(), version = version + 1 \
         WHERE org_id = $1 AND id = $2",
    ] {
        sqlx::query(statement)
            .bind(org_id)
            .bind(id.as_uuid())
            .execute(&mut **tx)
            .await?;
    }
    Ok(Ok(current))
}

/// A credential's columns as a [`CredentialRow`].
macro_rules! credential_columns {
    () => {
        concat!(
            "id, client_id, ",
            time!("created_at"),
            " AS created_at, ",
            time!("expires_at"),
            " AS expires_at, ",
            time!("last_used_at"),
            " AS last_used_at"
        )
    };
}

/// The agent's live credentials, the oldest first: two at most.
///
/// # Errors
/// The database.
pub async fn credentials(
    conn: &mut PgConnection,
    org_id: Uuid,
    id: ServicePrincipalId,
) -> Result<Vec<AgentCredential>, StoreError> {
    let rows: Vec<CredentialRow> = sqlx::query_as(concat!(
        "SELECT ",
        credential_columns!(),
        " FROM agent_credentials c WHERE c.org_id = $1 AND c.agent_id = $2 AND c.revoked_at IS NULL \
         AND c.expires_at > clock_timestamp() ORDER BY c.created_at, c.id"
    ))
    .bind(org_id)
    .bind(id.as_uuid())
    .fetch_all(&mut *conn)
    .await?;
    rows.iter().map(credential).collect()
}

/// Makes a credential that ends at `expires_at`, or as late as the organization allows. Its client id is its own id.
/// The secret is in this answer only.
///
/// # Errors
/// The database, or no random bytes.
pub async fn create_credential(
    conn: &mut PgConnection,
    org_id: Uuid,
    agent: ServicePrincipalId,
    expires_at: Option<Timestamp>,
    by: Uuid,
) -> Outcome<NewCredential> {
    if locked(conn, org_id, agent).await?.is_none() {
        return Ok(Err(Refused::NotFound));
    }
    let live: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM agent_credentials \
         WHERE org_id = $1 AND agent_id = $2 AND revoked_at IS NULL AND expires_at > clock_timestamp()",
    )
    .bind(org_id)
    .bind(agent.as_uuid())
    .fetch_one(&mut *conn)
    .await?;
    if live >= MAX_LIVE_CREDENTIALS {
        return Ok(Err(Refused::TooManyCredentials));
    }
    let id = AgentCredentialId::from_uuid(Uuid::new_v4());
    let client_id = id.to_string();
    let client_secret = crate::opaque::generate(SECRET_PREFIX, org_id)?;
    let (past, too_late, max_days): (bool, bool, i32) = sqlx::query_as(concat!(
        "WITH limits AS (SELECT clock_timestamp() AS now, coalesce(",
        crate::common::org_setting_text!("token.max_days"),
        "::int, $8) AS max_days), \
         wanted AS (SELECT coalesce($7::timestamptz, now + make_interval(days => max_days)) AS expires_at, \
                           coalesce($7::timestamptz <= now, false) AS past, \
                           coalesce($7::timestamptz > now + make_interval(days => max_days), false) AS too_late, \
                           max_days FROM limits), \
         made AS (INSERT INTO agent_credentials \
                      (org_id, id, agent_id, client_id, secret_hash, created_by, expires_at) \
                  SELECT $1, $2, $3, $4, $5, $6, expires_at FROM wanted WHERE NOT past AND NOT too_late) \
         SELECT past, too_late, max_days FROM wanted"
    ))
    .bind(org_id)
    .bind(id.as_uuid())
    .bind(agent.as_uuid())
    .bind(&client_id)
    .bind(crate::token::hash(client_secret.expose()).to_vec())
    .bind(by)
    .bind(expires_at.map(|t| t.to_string()))
    .bind(DEFAULT_MAX_DAYS)
    .fetch_one(&mut *conn)
    .await?;
    if past {
        return Ok(Err(invalid("expires_at", "Must be in the future.")));
    }
    if too_late {
        return Ok(Err(invalid(
            "expires_at",
            format!("Must be at most {max_days} days ahead."),
        )));
    }
    let row: CredentialRow = sqlx::query_as(concat!(
        "SELECT ",
        credential_columns!(),
        " FROM agent_credentials WHERE org_id = $1 AND id = $2"
    ))
    .bind(org_id)
    .bind(id.as_uuid())
    .fetch_one(&mut *conn)
    .await?;
    Ok(Ok(NewCredential {
        credential: credential(&row)?,
        client_secret,
    }))
}

/// Revokes a credential of the agent and ends its tokens; `false` for no live one of that id.
///
/// # Errors
/// The database.
pub async fn delete_credential(
    conn: &mut PgConnection,
    org_id: Uuid,
    agent: ServicePrincipalId,
    id: AgentCredentialId,
) -> Result<bool, StoreError> {
    let gone = sqlx::query(
        "UPDATE agent_credentials c SET revoked_at = now() \
         FROM agents a WHERE a.org_id = c.org_id AND a.id = c.agent_id AND a.deleted_at IS NULL \
           AND c.org_id = $1 AND c.agent_id = $2 AND c.id = $3 AND c.revoked_at IS NULL",
    )
    .bind(org_id)
    .bind(agent.as_uuid())
    .bind(id.as_uuid())
    .execute(&mut *conn)
    .await?
    .rows_affected();
    if gone == 0 {
        return Ok(false);
    }
    let saved = workspace_setting(conn).await?;
    for workspace in workspaces(conn, org_id).await? {
        set_workspace(conn, &workspace.to_string()).await?;
        sqlx::query(
            "DELETE FROM mcp_token_ids \
             WHERE org_id = $1 AND workspace_id = $2 AND principal_id = $3 AND client_id = $4",
        )
        .bind(org_id)
        .bind(workspace)
        .bind(agent.as_uuid())
        .bind(id.to_string())
        .execute(&mut *conn)
        .await?;
    }
    set_workspace(conn, &saved).await?;
    Ok(true)
}

/// Locks `workspace`'s permission version: every change of its roles waits here.
async fn lock_roles(
    conn: &mut PgConnection,
    org_id: Uuid,
    workspace: Uuid,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO workspace_permission_versions (org_id, workspace_id, version) VALUES ($1, $2, 0) \
         ON CONFLICT (org_id, workspace_id) DO UPDATE SET version = workspace_permission_versions.version",
    )
    .bind(org_id)
    .bind(workspace)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// Raises `workspace`'s permission version and appends `role.changed` with the agent's roles there.
async fn roles_changed(
    tx: &mut TenantTx,
    org_id: Uuid,
    workspace: Uuid,
    agent: Uuid,
    roles: &[&str],
    by: Uuid,
) -> Result<(), StoreError> {
    let seq: i64 = sqlx::query_scalar(
        "UPDATE workspace_permission_versions SET version = version + 1 \
         WHERE org_id = $1 AND workspace_id = $2 RETURNING version",
    )
    .bind(org_id)
    .bind(workspace)
    .fetch_one(&mut **tx)
    .await?;
    outbox::append(
        tx,
        &NewEvent {
            id: Uuid::new_v4(),
            kind: "role.changed".to_owned(),
            workspace_id: Some(workspace),
            subject_type: "workspace_permissions".to_owned(),
            subject_id: workspace,
            seq,
            actor: serde_json::json!({ "principal_id": by.to_string() }).to_string(),
            data: serde_json::json!({ "principal_id": agent.to_string(), "roles": roles })
                .to_string(),
            schema: 1,
        },
    )
    .await
}

/// Admits the agent to `workspace`, the transaction's, as a viewer. One that is in already keeps its role. The second
/// value is whether it was admitted now.
///
/// # Errors
/// The database.
pub async fn admit(
    tx: &mut TenantTx,
    org_id: Uuid,
    workspace: Uuid,
    id: ServicePrincipalId,
    by: Uuid,
) -> Outcome<(Agent, bool)> {
    let Some(agent) = locked(tx, org_id, id).await? else {
        return Ok(Err(Refused::NotFound));
    };
    lock_roles(tx, org_id, workspace).await?;
    let admitted: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM role_bindings WHERE org_id = $1 AND workspace_id = $2 AND principal_id = $3)",
    )
    .bind(org_id)
    .bind(workspace)
    .bind(id.as_uuid())
    .fetch_one(&mut **tx)
    .await?;
    if admitted {
        return Ok(Ok((agent, false)));
    }
    let ahead: Option<Option<String>> = sqlx::query_scalar(concat!(
        "DELETE FROM agent_workspace_limits WHERE org_id = $1 AND workspace_id = $2 AND agent_id = $3 \
         RETURNING CASE WHEN leaves_at > clock_timestamp() THEN ",
        time!("leaves_at"),
        " END"
    ))
    .bind(org_id)
    .bind(workspace)
    .bind(id.as_uuid())
    .fetch_optional(&mut **tx)
    .await?;
    if let Some(leaves_at) = ahead.flatten() {
        sqlx::query(
            "INSERT INTO agent_workspace_limits (org_id, workspace_id, agent_id, leaves_at, set_by) \
             VALUES ($1, $2, $3, $4::timestamptz, $5)",
        )
        .bind(org_id)
        .bind(workspace)
        .bind(id.as_uuid())
        .bind(leaves_at)
        .bind(by)
        .execute(&mut **tx)
        .await?;
    }
    sqlx::query(
        "INSERT INTO role_bindings (org_id, workspace_id, principal_id, role, bound_by) \
         VALUES ($1, $2, $3, 'viewer', $4)",
    )
    .bind(org_id)
    .bind(workspace)
    .bind(id.as_uuid())
    .bind(by)
    .execute(&mut **tx)
    .await?;
    roles_changed(tx, org_id, workspace, id.as_uuid(), &["viewer"], by).await?;
    Ok(Ok((agent, true)))
}

/// Takes the agent out of `workspace`, the transaction's: its tokens there end, its roles and grants go. The answer
/// is the agent.
///
/// # Errors
/// The database.
pub async fn remove(
    tx: &mut TenantTx,
    org_id: Uuid,
    workspace: Uuid,
    id: ServicePrincipalId,
    by: Uuid,
) -> Outcome<Agent> {
    let Some(agent) = locked(tx, org_id, id).await? else {
        return Ok(Err(Refused::NotFound));
    };
    lock_roles(tx, org_id, workspace).await?;
    let ends = end_tokens(tx, org_id, workspace, id.as_uuid(), by).await?;
    if !leave(tx, org_id, workspace, id.as_uuid(), by, &ends).await? {
        return Ok(Err(Refused::NotFound));
    }
    roles_changed(tx, org_id, workspace, id.as_uuid(), &[], by).await?;
    Ok(Ok(agent))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_is_trimmed_and_bounded() {
        assert_eq!(line("purpose", "  a b ", 3), Ok("a b".to_owned()));
        for bad in ["", "   ", "abcd", "a\nb"] {
            assert!(
                matches!(
                    line("purpose", bad, 3),
                    Err(Refused::Invalid {
                        field: "purpose",
                        ..
                    })
                ),
                "{bad:?}"
            );
        }
    }

    #[test]
    fn empty_software_is_none() {
        assert_eq!(software(Some("  ")), Ok(None));
        assert_eq!(software(None), Ok(None));
        assert_eq!(software(Some("codex")), Ok(Some("codex".to_owned())));
    }

    #[test]
    fn an_unknown_standing_is_the_stronger_one() {
        assert_eq!(standing_of("owner"), Standing::Owner);
        assert_eq!(standing_of("something"), Standing::OrgAdmin);
    }
}
