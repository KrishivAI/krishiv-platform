// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The organization's teams (`principals` of kind `team` and `team_members`, `/org/teams`; ID1-5): the reads and changes behind
//! [`crate::org::TEAMS`] to [`crate::org::TEAM_MEMBER_REMOVE`]. Each change works in the caller's organization
//! transaction, so the handler writes its audit record in the same one.
//!
//! **A team's answer** carries `member_count` and `workspaces` (its direct memberships with the strongest role
//! bound to it there), read as [`crate::people`] reads a person's: one workspace transaction per live workspace,
//! after the organization's read. A change answers the row of its own transaction and the handler adds the
//! workspaces after the commit.
//!
//! **Names** are unique in the organization by their fold: a taken one is [`Refused::NameTaken`], and the index
//! `principals_team_name` refuses the second of two creates or renames that race (answered the same).
//!
//! **Members** are people and service principals, never a team or an agent (`400`; a team in a team is no rule
//! the decision function follows). A `pending` or `deactivated` person and a deactivated service principal may be
//! added: the decision function denies a principal by its state before any team is read, so the row gives them
//! nothing until they are active, and an admin can set up a team before its people have signed in. A repeated add
//! is `409` [`Refused::AlreadyMember`]; removing a principal that is no member is `404` [`Refused::NotMember`].
//!
//! **Rights move.** An add or a remove changes what the member may do in every workspace where the team holds a
//! grant or a role binding, so both raise the permission version of every workspace of the organization
//! (`principal_state::raise_versions`) and the team's own version (its `member_count` changed). A remove also
//! writes `team.member_removed` (data `team_id`, `principal_id`), on which the decision cache drops the
//! organization's entries and the kernel service and the sandbox manager stop what the member runs.
//!
//! **Delete** removes the team's memberships (its `team_members` rows, a `team.member_removed` event for each
//! member), the `org_grants` it holds and the ones on it (`MANAGE` on the team), and in each workspace its
//! `workspace_members`, `role_bindings` and `grants` rows; then `principal.state_changed` (`removed`) and the
//! version raise of `principal_state::announce`, and the row. A team bound to the organization admin role is
//! refused (`409` [`Refused::InUse`] naming `org_role_bindings`): that binding goes through
//! `/org/role-bindings`, whose last-admin rule a delete here would skip. No `grant.delete` or `role_binding.set`
//! record is written for what goes with the team: the answer counts it ([`Removed`]) for the `team.delete`
//! record's details, and each object a deleted grant was on has its `grant_versions` row raised, so a share
//! dialog's `If-Match` read before the delete is stale after it.
//!
//! A team that costs are charged to is refused too (`409` [`Refused::Charged`]): a job of a live workspace names it as
//! its owner team, or a live workspace as its default (`krishiv_platform_store::owner_team`). The answer has the counts
//! and no names, for the admin may not see every workspace. The runs and the usage of the past keep the id and do not
//! hold the team. The jobs and the default of a deleted workspace do not count, for nobody can change them there. Both
//! are cleared with the team, so a restored workspace names no team that is gone: its jobs have no owner team.
//!
//! **Locks.** A member change holds the team's row `FOR NO KEY UPDATE` (the version raise), which a grant's or a
//! membership's foreign-key check (`FOR KEY SHARE`) does not wait on; the delete holds it `FOR UPDATE` from the
//! start, so no grant, binding or membership of the team lands after it is read, as
//! [`crate::service_principal::delete`] does.

use krishiv_platform_api::IfMatch;
use krishiv_platform_store::settings::{clear_owner_team_default, owner_team_default};
use krishiv_platform_store::{Store, StoreError, TenantTx};
use krishiv_platform_types::names::{ResourceNameError, resource_name_key};
use krishiv_platform_types::{
    PersonId, PlatformId as _, PrincipalKind, PrincipalRef, ServicePrincipalId, TeamId,
};
use sqlx::PgConnection;
use uuid::Uuid;

use crate::org::{Member, Named, Team};
use crate::people::{live_workspaces, memberships};
use crate::principal_state::{
    self, Change, GRANTS_DELETE, org_event, raise_versions, raise_versions_left, set_workspace,
    workspace_setting, workspaces, workspaces_by_state,
};

/// The unique index of a team's name fold.
const NAME_INDEX: &str = "principals_team_name";

/// The foreign key of a job's owner team.
const JOB_TEAM_KEY: &str = "jobs_owner_team_fk";

/// Why a change was not made; nothing was written.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Refused {
    /// No team of that id in the organization (`404`).
    #[error("no such team")]
    NotFound,
    /// `If-Match` names another version (`412`).
    #[error("the team has another version")]
    StaleVersion,
    /// Another team has the name's fold (`409`); the name as asked.
    #[error("a team named {0:?} exists")]
    NameTaken(String),
    /// The principal is a member already (`409`).
    #[error("the principal is a member already")]
    AlreadyMember,
    /// The principal is no member of the team (`404`).
    #[error("the principal is no member")]
    NotMember,
    /// A delete of a team that still holds rows only their own route removes (`409 principal_in_use`).
    #[error("the team still holds {0:?}")]
    InUse(Vec<&'static str>),
    /// A delete of a team that costs are charged to (`409 principal_in_use`).
    #[error("the team is the owner team of {} jobs and the default of {} workspaces", .0.jobs, .0.defaults)]
    Charged(Charged),
    /// The name is not one a resource takes (`400`): the name as asked and why.
    #[error("{name:?}: {why}")]
    Name {
        /// The name as asked.
        name: String,
        /// The rule it breaks.
        why: ResourceNameError,
    },
    /// A field is not valid (`400`): the field's name and the problem.
    #[error("{field}: {problem}")]
    Invalid {
        /// The field.
        field: &'static str,
        /// What is wrong.
        problem: String,
    },
}

/// A row as the reads select it: id, name, version, `created_at` (RFC 3339), member count.
type Row = (Uuid, String, i64, String, i64);

/// The columns of a [`Row`] over `principals p`, as a literal (`sqlx` takes a `'static` statement).
macro_rules! columns {
    () => {
        "p.id, p.name, p.version, \
         to_char(p.created_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"'), \
         (SELECT count(*) FROM team_members m WHERE m.org_id = p.org_id AND m.team_id = p.id)"
    };
}

fn team(row: Row) -> Team {
    let (id, name, version, created_at, member_count) = row;
    Team {
        id: TeamId::from_uuid(id),
        name,
        member_count,
        workspaces: Vec::new(),
        version,
        created_at,
    }
}

/// Fills each team's `workspaces` (see the module doc).
///
/// # Errors
/// The database.
pub async fn with_workspaces(
    store: &Store,
    org_id: Uuid,
    teams: &mut [Team],
) -> Result<(), StoreError> {
    if teams.is_empty() {
        return Ok(());
    }
    let mut tx = store.organization(org_id).await?;
    let spaces = live_workspaces(&mut tx, org_id).await?;
    tx.rollback().await?;
    let ids: Vec<Uuid> = teams.iter().map(|t| t.id.as_uuid()).collect();
    for (member, role) in memberships(store, org_id, &spaces, &ids).await? {
        if let Some(t) = teams.iter_mut().find(|t| t.id.as_uuid() == member) {
            t.workspaces.push(role);
        }
    }
    Ok(())
}

/// One page of the organization's teams by name key, then id, after `after` (the last item's name key and id),
/// with their workspaces; the second value is whether more follow. `size` is at least 1.
///
/// # Errors
/// The database.
pub async fn list(
    store: &Store,
    org_id: Uuid,
    after: Option<(&str, Uuid)>,
    size: u32,
) -> Result<(Vec<Team>, bool), StoreError> {
    let mut tx = store.organization(org_id).await?;
    let mut rows: Vec<Row> = sqlx::query_as(concat!(
        "SELECT ",
        columns!(),
        " FROM principals p WHERE p.org_id = $1 AND p.kind = 'team' \
         AND ($2::text IS NULL OR (p.name_key, p.id) > ($2, $3)) ORDER BY p.name_key, p.id LIMIT $4"
    ))
    .bind(org_id)
    .bind(after.map(|(key, _)| key))
    .bind(after.map(|(_, id)| id))
    .bind(i64::from(size) + 1)
    .fetch_all(&mut *tx)
    .await?;
    tx.rollback().await?;
    let size = usize::try_from(size).unwrap_or(usize::MAX);
    let more = rows.len() > size;
    rows.truncate(size);
    let mut teams: Vec<Team> = rows.into_iter().map(team).collect();
    with_workspaces(store, org_id, &mut teams).await?;
    Ok((teams, more))
}

/// One team of the organization with its workspaces; `None` for no team of that id.
///
/// # Errors
/// The database.
pub async fn get(store: &Store, org_id: Uuid, id: TeamId) -> Result<Option<Team>, StoreError> {
    let mut tx = store.organization(org_id).await?;
    let found = row(&mut tx, org_id, id).await?;
    tx.rollback().await?;
    let Some(found) = found else {
        return Ok(None);
    };
    let mut teams = [found];
    with_workspaces(store, org_id, &mut teams).await?;
    let [found] = teams;
    Ok(Some(found))
}

/// The team's row in `conn`'s transaction, without its workspaces; `None` for no team of that id.
///
/// # Errors
/// The database.
pub async fn row(
    conn: &mut PgConnection,
    org_id: Uuid,
    id: TeamId,
) -> Result<Option<Team>, sqlx::Error> {
    let found: Option<Row> = sqlx::query_as(concat!(
        "SELECT ",
        columns!(),
        " FROM principals p WHERE p.org_id = $1 AND p.id = $2 AND p.kind = 'team'"
    ))
    .bind(org_id)
    .bind(id.as_uuid())
    .fetch_optional(&mut *conn)
    .await?;
    Ok(found.map(team))
}

/// The key of `name`, or the refusal of one no resource takes.
fn valid(name: &str) -> Result<String, Refused> {
    resource_name_key(name).map_err(|why| Refused::Name {
        name: name.to_owned(),
        why,
    })
}

/// Whether another team than `except` has the fold `key`.
async fn name_taken(
    conn: &mut PgConnection,
    org_id: Uuid,
    key: &str,
    except: Option<Uuid>,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM principals WHERE org_id = $1 AND kind = 'team' AND name_key = $2 \
         AND id IS DISTINCT FROM $3)",
    )
    .bind(org_id)
    .bind(key)
    .bind(except)
    .fetch_one(&mut *conn)
    .await
}

/// A unique violation on [`NAME_INDEX`] (a create or rename that raced another) as [`Refused::NameTaken`].
fn raced(error: sqlx::Error, name: &str) -> Result<Result<Team, Refused>, sqlx::Error> {
    if error
        .as_database_error()
        .is_some_and(|d| d.constraint() == Some(NAME_INDEX))
    {
        Ok(Err(Refused::NameTaken(name.to_owned())))
    } else {
        Err(error)
    }
}

/// Makes a team with no members.
///
/// # Errors
/// The database.
pub async fn create(
    conn: &mut PgConnection,
    org_id: Uuid,
    new: &Named,
) -> Result<Result<Team, Refused>, sqlx::Error> {
    let name = &new.name;
    let key = match valid(name) {
        Ok(key) => key,
        Err(refused) => return Ok(Err(refused)),
    };
    if name_taken(conn, org_id, &key, None).await? {
        return Ok(Err(Refused::NameTaken(name.clone())));
    }
    let made: Result<Row, sqlx::Error> = sqlx::query_as(concat!(
        "WITH p AS (INSERT INTO principals (org_id, id, kind, name, name_key) \
         VALUES ($1, $2, 'team', $3, $4) RETURNING *) SELECT ",
        columns!(),
        " FROM p"
    ))
    .bind(org_id)
    .bind(Uuid::new_v4())
    .bind(name)
    .bind(&key)
    .fetch_one(&mut *conn)
    .await;
    match made {
        Ok(row) => Ok(Ok(team(row))),
        Err(e) => raced(e, name),
    }
}

/// Renames a team (a merge patch of [`Named`]) at the `If-Match` version; the same name keeps the version,
/// also a name older than the naming rules. The second value is whether a row was written.
///
/// # Errors
/// The database.
pub async fn rename(
    conn: &mut PgConnection,
    org_id: Uuid,
    id: TeamId,
    if_match: &IfMatch,
    patch: &Named,
) -> Result<Result<(Team, bool), Refused>, sqlx::Error> {
    let name = &patch.name;
    let current = match locked(conn, org_id, id, Some(if_match), Lock::NoKey).await? {
        Ok(current) => current,
        Err(refused) => return Ok(Err(refused)),
    };
    if current.name == *name {
        return Ok(Ok((current, false)));
    }
    let key = match valid(name) {
        Ok(key) => key,
        Err(refused) => return Ok(Err(refused)),
    };
    if name_taken(conn, org_id, &key, Some(id.as_uuid())).await? {
        return Ok(Err(Refused::NameTaken(name.clone())));
    }
    let changed: Result<Row, sqlx::Error> = sqlx::query_as(concat!(
        "WITH p AS (UPDATE principals SET name = $3, name_key = $4, version = version + 1 \
         WHERE org_id = $1 AND id = $2 RETURNING *) SELECT ",
        columns!(),
        " FROM p"
    ))
    .bind(org_id)
    .bind(id.as_uuid())
    .bind(name)
    .bind(&key)
    .fetch_one(&mut *conn)
    .await;
    Ok(match changed {
        Ok(row) => Ok((team(row), true)),
        Err(e) => raced(e, name)?.map(|t| (t, true)),
    })
}

/// What costs are charged to a team, over the live workspaces of the organization.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Charged {
    /// The jobs of live workspaces whose owner team it is.
    pub jobs: i64,
    /// The live workspaces whose `owner_team.default` it is.
    pub defaults: i64,
}

/// Counts what is charged to the team. Its row is locked, so nothing is added before the transaction ends.
async fn charged(tx: &mut TenantTx, org_id: Uuid, id: TeamId) -> Result<Charged, StoreError> {
    let mut found = Charged::default();
    let saved = workspace_setting(tx).await?;
    for workspace in workspaces_by_state(tx, org_id, false).await? {
        set_workspace(tx, &workspace.to_string()).await?;
        found.jobs += sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM jobs WHERE org_id = $1 AND workspace_id = $2 AND owner_team_id = $3",
        )
        .bind(org_id)
        .bind(workspace)
        .bind(id.as_uuid())
        .fetch_one(&mut **tx)
        .await?;
        if owner_team_default(tx).await? == Some(id.as_uuid()) {
            found.defaults += 1;
        }
    }
    set_workspace(tx, &saved).await?;
    Ok(found)
}

/// What went with a deleted team: row counts for the `team.delete` record's details.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Removed {
    /// Its `team_members` rows.
    pub members: u64,
    /// The `org_grants` it held and the ones on it.
    pub org_grants: u64,
    /// Its `grants` rows, in every workspace.
    pub grants: u64,
    /// Its `role_bindings` rows, in every workspace.
    pub role_bindings: u64,
    /// Its `workspace_members` rows.
    pub memberships: u64,
    /// The deleted workspaces whose `owner_team.default` it was.
    pub defaults: u64,
    /// The jobs of deleted workspaces whose owner team it was.
    pub jobs: u64,
}

/// Deletes a team at the `If-Match` version with its memberships, grants and bindings (see the module doc). The
/// answer is the row as it was and what went with it, for the handler's record. `actor` is who did it, for the
/// events.
///
/// # Errors
/// The database.
pub async fn delete(
    tx: &mut TenantTx,
    org_id: Uuid,
    id: TeamId,
    if_match: &IfMatch,
    actor: Uuid,
) -> Result<Result<(Team, Removed), Refused>, StoreError> {
    let gone = match locked(tx, org_id, id, Some(if_match), Lock::Key).await? {
        Ok(current) => current,
        Err(refused) => return Ok(Err(refused)),
    };
    let team_id = id.as_uuid();
    let (admin,): (i64,) = sqlx::query_as(
        "SELECT count(*) FROM org_role_bindings WHERE org_id = $1 AND principal_id = $2",
    )
    .bind(org_id)
    .bind(team_id)
    .fetch_one(&mut **tx)
    .await?;
    // A deleted agent counts too: its row, kept for the audit trail, still names its owner.
    let owns: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM agents WHERE org_id = $1 AND owner_id = $2)",
    )
    .bind(org_id)
    .bind(team_id)
    .fetch_one(&mut **tx)
    .await?;
    let held: Vec<&'static str> = [
        (admin > 0).then_some("org_role_bindings"),
        owns.then_some("agents"),
    ]
    .into_iter()
    .flatten()
    .collect();
    if !held.is_empty() {
        return Ok(Err(Refused::InUse(held)));
    }
    let charged = charged(tx, org_id, id).await?;
    if charged != Charged::default() {
        return Ok(Err(Refused::Charged(charged)));
    }
    let members: Vec<Uuid> = sqlx::query_scalar(
        "DELETE FROM team_members WHERE org_id = $1 AND team_id = $2 RETURNING principal_id",
    )
    .bind(org_id)
    .bind(team_id)
    .fetch_all(&mut **tx)
    .await?;
    let mut removed = Removed {
        members: members.len() as u64,
        ..Removed::default()
    };
    removed.org_grants = sqlx::query(
        "DELETE FROM org_grants WHERE org_id = $1 \
         AND (grantee_id = $2 OR (object_type = 'team' AND object_id = $2::text))",
    )
    .bind(org_id)
    .bind(team_id)
    .execute(&mut **tx)
    .await?
    .rows_affected();
    let saved = workspace_setting(tx).await?;
    for workspace in workspaces(tx, org_id).await? {
        set_workspace(tx, &workspace.to_string()).await?;
        let (grants,): (i64,) = sqlx::query_as(GRANTS_DELETE)
            .bind(org_id)
            .bind(team_id)
            .fetch_one(&mut **tx)
            .await?;
        removed.grants += grants.unsigned_abs();
        for (&statement, count) in [
            "DELETE FROM role_bindings WHERE org_id = $1 AND principal_id = $2",
            "DELETE FROM workspace_members WHERE org_id = $1 AND principal_id = $2",
        ]
        .iter()
        .zip([&mut removed.role_bindings, &mut removed.memberships])
        {
            *count += sqlx::query(statement)
                .bind(org_id)
                .bind(team_id)
                .execute(&mut **tx)
                .await?
                .rows_affected();
        }
        // Only a deleted workspace still has it here ([`charged`]), or one that was restored since that count.
        removed.defaults += u64::from(clear_owner_team_default(tx, team_id).await?);
        // The statement reads the state itself: the jobs of a workspace that was restored since that count keep the
        // team, and the key refuses the delete.
        removed.jobs += sqlx::query(
            "UPDATE jobs SET owner_team_id = NULL, version = version + 1, updated_at = now() \
             WHERE org_id = $1 AND workspace_id = $2 AND owner_team_id = $3 \
               AND EXISTS (SELECT 1 FROM workspaces w \
                           WHERE w.org_id = $1 AND w.id = $2 AND w.deleted_at IS NOT NULL)",
        )
        .bind(org_id)
        .bind(workspace)
        .bind(team_id)
        .execute(&mut **tx)
        .await?
        .rows_affected();
    }
    set_workspace(tx, &saved).await?;
    let mut members = members;
    members.sort_unstable();
    for member in members {
        member_removed(tx, org_id, team_id, member, actor).await?;
    }
    principal_state::announce(tx, org_id, team_id, actor, Change::Removed).await?;
    let deleted =
        sqlx::query("DELETE FROM principals WHERE org_id = $1 AND id = $2 AND kind = 'team'")
            .bind(org_id)
            .bind(team_id)
            .execute(&mut **tx)
            .await;
    match deleted {
        Ok(_) => Ok(Ok((gone, removed))),
        // A job that the counts did not see: the key says that there is one, not how many.
        Err(e)
            if e.as_database_error()
                .is_some_and(|d| d.constraint() == Some(JOB_TEAM_KEY)) =>
        {
            Ok(Err(Refused::Charged(Charged {
                jobs: 1,
                defaults: 0,
            })))
        }
        Err(e) => Err(e.into()),
    }
}

/// `team.member_removed` for `member` of `team` (see the module doc).
async fn member_removed(
    tx: &mut TenantTx,
    org_id: Uuid,
    team: Uuid,
    member: Uuid,
    actor: Uuid,
) -> Result<(), StoreError> {
    let data =
        serde_json::json!({ "team_id": team.to_string(), "principal_id": member.to_string() });
    org_event(tx, org_id, "team.member_removed", team, actor, &data).await
}

/// Where a page of members starts: after the member with this name fold and id.
pub type MemberAfter<'a> = (&'a str, Uuid);

/// A member row: id, kind, name, `name_key`, email, `added_at` (RFC 3339).
type MemberRow = (Uuid, String, String, String, Option<String>, String);

/// The member columns over `team_members m JOIN principals p`, as a literal.
macro_rules! member_columns {
    () => {
        "p.id, p.kind, p.name, p.name_key, p.email, \
         to_char(m.added_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"')"
    };
}

/// A member row as the answer and its page key (`name_key`, id).
fn member(row: MemberRow) -> Result<((String, Uuid), Member), StoreError> {
    let (id, kind, name, name_key, email, added_at) = row;
    let (kind, wire) = match kind.as_str() {
        "person" => (PrincipalKind::Person, PersonId::from_uuid(id).to_string()),
        "service" => (
            PrincipalKind::ServicePrincipal,
            ServicePrincipalId::from_uuid(id).to_string(),
        ),
        other => {
            return Err(StoreError::Schema(format!(
                "team member {id} of kind `{other}`"
            )));
        }
    };
    Ok((
        (name_key, id),
        Member {
            id: wire.clone(),
            principal: PrincipalRef {
                kind,
                id: wire,
                name: None,
            },
            name,
            email,
            added_at,
            through: Vec::new(),
        },
    ))
}

/// One page of the team's members by name fold, then id, after `after`; each with its page key (`name_key`, id).
/// The second value is whether more follow; `None` for no team of that id.
///
/// # Errors
/// The database; [`StoreError::Schema`] for a member that is neither a person nor a service principal.
pub async fn members(
    conn: &mut PgConnection,
    org_id: Uuid,
    id: TeamId,
    after: Option<MemberAfter<'_>>,
    size: u32,
) -> Result<Option<(Vec<((String, Uuid), Member)>, bool)>, StoreError> {
    if row(conn, org_id, id).await?.is_none() {
        return Ok(None);
    }
    let mut rows: Vec<MemberRow> = sqlx::query_as(concat!(
        "SELECT ",
        member_columns!(),
        " FROM team_members m JOIN principals p ON p.org_id = m.org_id AND p.id = m.principal_id \
         WHERE m.org_id = $1 AND m.team_id = $2 \
         AND ($3::text IS NULL OR (p.name_key, p.id) > ($3, $4)) ORDER BY p.name_key, p.id LIMIT $5"
    ))
    .bind(org_id)
    .bind(id.as_uuid())
    .bind(after.map(|(key, _)| key))
    .bind(after.map(|(_, id)| id))
    .bind(i64::from(size) + 1)
    .fetch_all(&mut *conn)
    .await?;
    let size = usize::try_from(size).unwrap_or(usize::MAX);
    let more = rows.len() > size;
    rows.truncate(size);
    let page = rows.into_iter().map(member).collect::<Result<_, _>>()?;
    Ok(Some((page, more)))
}

/// The principal a `principal` field or a `{principal}` path names: a person's or a service principal's id.
fn principal_of(text: &str) -> Option<(Uuid, &'static str)> {
    if let Ok(person) = text.parse::<PersonId>() {
        return Some((person.as_uuid(), "person"));
    }
    text.parse::<ServicePrincipalId>()
        .ok()
        .map(|sp| (sp.as_uuid(), "service"))
}

/// The refusal of a `principal` field.
fn bad_principal(problem: &str) -> Refused {
    Refused::Invalid {
        field: "principal",
        problem: problem.to_owned(),
    }
}

/// Adds the person or service principal `principal` (its id text) to the team (see the module doc); the answer
/// is the new member.
///
/// # Errors
/// The database.
pub async fn add_member(
    tx: &mut TenantTx,
    org_id: Uuid,
    id: TeamId,
    principal: &str,
) -> Result<Result<Member, Refused>, StoreError> {
    let Some((member_id, kind)) = principal_of(principal) else {
        return Ok(Err(bad_principal(
            "Not a person's or a service principal's id; a team's members are people and service \
             principals.",
        )));
    };
    if let Err(refused) = locked(tx, org_id, id, None, Lock::NoKey).await? {
        return Ok(Err(refused));
    }
    let found: Option<String> =
        sqlx::query_scalar("SELECT kind FROM principals WHERE org_id = $1 AND id = $2")
            .bind(org_id)
            .bind(member_id)
            .fetch_optional(&mut **tx)
            .await?;
    if found.as_deref() != Some(kind) {
        return Ok(Err(bad_principal("No such principal in the organization.")));
    }
    let added: Option<MemberRow> = sqlx::query_as(concat!(
        "WITH m AS (INSERT INTO team_members (org_id, team_id, principal_id) VALUES ($1, $2, $3) \
         ON CONFLICT DO NOTHING RETURNING *) SELECT ",
        member_columns!(),
        " FROM m JOIN principals p ON p.org_id = m.org_id AND p.id = m.principal_id"
    ))
    .bind(org_id)
    .bind(id.as_uuid())
    .bind(member_id)
    .fetch_optional(&mut **tx)
    .await?;
    let Some(added) = added else {
        return Ok(Err(Refused::AlreadyMember));
    };
    bump(tx, org_id, id).await?;
    raise_versions(tx, org_id).await?;
    Ok(Ok(member(added)?.1))
}

/// Takes `principal` (its id text) out of the team and writes `team.member_removed` (see the module doc); the
/// answer is the member as it was and the agents of a team with no active person left, which are suspended, for the
/// handler's record. `actor` is who did it, for the event.
///
/// # Errors
/// The database.
pub async fn remove_member(
    tx: &mut TenantTx,
    org_id: Uuid,
    id: TeamId,
    principal: &str,
    actor: Uuid,
) -> Result<Result<(Member, Vec<ServicePrincipalId>), Refused>, StoreError> {
    let Some((member_id, kind)) = principal_of(principal) else {
        return Ok(Err(Refused::NotMember));
    };
    if let Err(refused) = locked(tx, org_id, id, None, Lock::NoKey).await? {
        return Ok(Err(refused));
    }
    let removed: Option<MemberRow> = sqlx::query_as(concat!(
        "WITH m AS (DELETE FROM team_members WHERE org_id = $1 AND team_id = $2 AND principal_id = $3 \
         AND EXISTS (SELECT 1 FROM principals k WHERE k.org_id = $1 AND k.id = $3 AND k.kind = $4) RETURNING *) SELECT ",
        member_columns!(),
        " FROM m JOIN principals p ON p.org_id = m.org_id AND p.id = m.principal_id"
    ))
    .bind(org_id)
    .bind(id.as_uuid())
    .bind(member_id)
    // An id written with the other kind's prefix names no member, as in an add.
    .bind(kind)
    .fetch_optional(&mut **tx)
    .await?;
    let Some(removed) = removed else {
        return Ok(Err(Refused::NotMember));
    };
    bump(tx, org_id, id).await?;
    let suspended = crate::agent::teams_left(tx, org_id, &[id.as_uuid()], actor).await?;
    raise_versions_left(tx, org_id).await?;
    member_removed(tx, org_id, id.as_uuid(), member_id, actor).await?;
    Ok(Ok((member(removed)?.1, suspended)))
}

/// Raises the team's version (its `member_count` changed); the caller holds the row.
async fn bump(tx: &mut TenantTx, org_id: Uuid, id: TeamId) -> Result<(), sqlx::Error> {
    sqlx::query("UPDATE principals SET version = version + 1 WHERE org_id = $1 AND id = $2")
        .bind(org_id)
        .bind(id.as_uuid())
        .execute(&mut **tx)
        .await
        .map(|_| ())
}

/// How [`locked`] holds the row (see the module doc).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Lock {
    /// `FOR NO KEY UPDATE`: a foreign-key check of a new grant, binding or membership does not wait on it.
    NoKey,
    /// `FOR UPDATE`: nothing that names the team by a foreign key lands until the transaction ends.
    Key,
}

/// Locks the team's row and answers it (no workspaces), its version checked against `if_match` when given.
async fn locked(
    conn: &mut PgConnection,
    org_id: Uuid,
    id: TeamId,
    if_match: Option<&IfMatch>,
    lock: Lock,
) -> Result<Result<Team, Refused>, sqlx::Error> {
    // The member count is a subquery, which `FOR UPDATE` cannot sit beside: lock first, then read the row.
    let statement = match lock {
        Lock::NoKey => {
            "SELECT 1 FROM principals WHERE org_id = $1 AND id = $2 AND kind = 'team' FOR NO KEY UPDATE"
        }
        Lock::Key => {
            "SELECT 1 FROM principals WHERE org_id = $1 AND id = $2 AND kind = 'team' FOR UPDATE"
        }
    };
    let held: Option<i32> = sqlx::query_scalar(statement)
        .bind(org_id)
        .bind(id.as_uuid())
        .fetch_optional(&mut *conn)
        .await?;
    if held.is_none() {
        return Ok(Err(Refused::NotFound));
    }
    let Some(current) = row(conn, org_id, id).await? else {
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
