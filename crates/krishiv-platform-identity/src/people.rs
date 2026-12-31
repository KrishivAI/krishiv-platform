// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The read behind `GET /api/v1/org/people` and `GET /api/v1/org/people/{person}` (the `GET /api/v1/org/people`
//! rows row): each [`Person`] with its last sign-in, its teams and its direct workspace memberships, so the
//! list makes no call per row.
//!
//! **Two kinds of transaction.** People, teams and credentials are organization tables, read in one
//! [`Store::organization`] transaction. Workspace memberships and role bindings are workspace tables, which an
//! organization's transaction does not see (`tenancy.md` section 4), and no function of ours reads them across
//! workspaces (section 5's closed list). So the read takes the organization's live workspaces from the first
//! transaction, then one [`Store::workspace`] transaction each, naming only the page's people. The cost is one
//! short read per workspace, not per person; the page is not one snapshot across workspaces, which a list page
//! does not need.
//!
//! **Order.** By the name's fold (`name_key`), then the id: a total order, so a page token resumes exactly.
//!
//! **Needs a reset** (section 6a rule 1): an `active` person outside the enrolment window (`enrol_until` absent
//! or past) with no credential the organization's `sign_in.methods` (rule 3) accepts: a passkey, or a password
//! with a one-time code, under `password_and_second_step` (the default); a passkey under `passkey_only`; a bound
//! OIDC subject of an enabled provider under `oidc_only` (a subject whose provider is disabled or deleted stays
//! bound but is no way in; [`crate::oidc_provider`] counts it the same).

use krishiv_platform_store::{Store, StoreError};
use krishiv_platform_types::{PersonId, PlatformId as _, TeamId, WorkspaceId};
use uuid::Uuid;

use crate::org::{Person, PersonState, TeamRef, WorkspaceRole};

/// Where a page starts: after the person with this name fold and id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct After {
    /// The last item's `name_key`.
    pub name_key: String,
    /// The last item's id.
    pub id: Uuid,
}

/// One page of people.
#[derive(Debug, Clone, PartialEq)]
pub struct PeoplePage {
    /// The people, in the list's order.
    pub people: Vec<Person>,
    /// Where the next page starts; `None` on the last.
    pub next: Option<After>,
}

/// One row of the organization's read.
type PersonRow = (
    Uuid,
    String,
    String,
    String,
    String,
    bool,
    i64,
    String,
    Option<String>,
);

/// SQL: the head of a statement that reads [`needs_reset`]: `methods`, the organization's (`$1`) sign-in method and second steps.
/// A setting's absence is its default.
macro_rules! methods_cte {
    () => {
        concat!(
            "WITH methods AS (SELECT coalesce(",
            $crate::common::org_setting_text!("sign_in.methods"),
            ", 'password_and_second_step') AS m, coalesce(",
            $crate::common::org_setting_text!("sign_in.second_steps"),
            ", '[\"passkey\", \"totp\", \"recovery\"]')::jsonb AS s) "
        )
    };
}
pub(crate) use methods_cte;

/// SQL: whether the person `p` needs a reset (the module doc's rule), after [`methods_cte`] and beside
/// [`has_credentials`]. One text for the list and the overview's count, so the two never disagree.
macro_rules! needs_reset {
    () => {
        "(p.state = 'active' AND (p.enrol_until IS NULL OR p.enrol_until <= clock_timestamp()) AND NOT ( \
           CASE (SELECT m FROM methods) \
               WHEN 'passkey_only' THEN has.passkey \
               WHEN 'oidc_only' THEN has.oidc \
               ELSE (has.passkey AND (SELECT s FROM methods) ? 'passkey') \
                   OR (has.password AND has.totp AND (SELECT s FROM methods) ? 'totp') \
           END)) "
    };
}
pub(crate) use needs_reset;

/// SQL: the join that gives the person `p` their credentials by kind, as `has`.
macro_rules! has_credentials {
    () => {
        "CROSS JOIN LATERAL ( \
    SELECT bool_or(c.kind = 'passkey') IS TRUE AS passkey, \
           bool_or(c.kind = 'password') IS TRUE AS password, \
           bool_or(c.kind = 'totp') IS TRUE AS totp, \
           EXISTS (SELECT 1 FROM oidc_subjects o JOIN enabled_sign_in_providers v \
                     ON v.org_id = o.org_id AND v.subject_issuer = o.issuer \
                   WHERE o.org_id = p.org_id AND o.principal_id = p.id) AS oidc \
    FROM credentials c WHERE c.org_id = p.org_id AND c.principal_id = p.id) has "
    };
}
pub(crate) use has_credentials;

/// The organization transaction's statement: the persons of the page (`$2` and `$3` the start, `$4` the size plus
/// one) with their `needs_reset`.
const PEOPLE: &str = concat!(
    methods_cte!(),
    "SELECT p.id, p.name, p.name_key, p.email, p.state, ",
    needs_reset!(),
    "AS needs_reset, \
       p.version, \
       to_char(p.created_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"'), \
       to_char(p.last_sign_in_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') \
FROM principals p ",
    has_credentials!(),
    "WHERE p.org_id = $1 AND p.kind = 'person' \
  AND ($2::text IS NULL OR (p.name_key, p.id) > ($2, $3)) \
  AND ($5::uuid IS NULL OR p.id = $5) \
ORDER BY p.name_key, p.id \
LIMIT $4"
);

/// The page's teams, by the team's name fold.
const TEAMS: &str = "\
SELECT m.principal_id, t.id, t.name FROM team_members m \
JOIN principals t ON t.org_id = m.org_id AND t.id = m.team_id \
WHERE m.org_id = $1 AND m.principal_id = ANY($2) \
ORDER BY t.name_key, t.id";

/// The organization's live workspaces, by name fold.
const WORKSPACES: &str = "\
SELECT id, name FROM workspaces WHERE org_id = $1 AND deleted_at IS NULL ORDER BY name_key, id";

/// In one workspace's transaction: the page's direct members and the strongest role each holds there, `member`
/// for none.
const MEMBERS: &str = "\
SELECT m.principal_id, \
       coalesce((SELECT r.role FROM role_bindings r \
                 WHERE r.org_id = m.org_id AND r.workspace_id = m.workspace_id AND r.principal_id = m.principal_id \
                 ORDER BY CASE r.role WHEN 'admin' THEN 0 WHEN 'operator' THEN 1 ELSE 2 END LIMIT 1), \
                'member') \
FROM workspace_members m \
WHERE m.org_id = $1 AND m.workspace_id = $2 AND m.principal_id = ANY($3)";

/// One page of the organization's people, `size` at most, after `after`.
///
/// # Errors
/// A database refusal; [`StoreError::Schema`] for a stored state that is not a [`PersonState`].
pub async fn list(
    store: &Store,
    org_id: Uuid,
    after: Option<&After>,
    size: u32,
) -> Result<PeoplePage, StoreError> {
    let (people, more) = read(store, org_id, after, None, size).await?;
    let next = if more {
        people.last().map(|(key, person)| After {
            name_key: key.clone(),
            id: person.id.as_uuid(),
        })
    } else {
        None
    };
    Ok(PeoplePage {
        people: people.into_iter().map(|(_, p)| p).collect(),
        next,
    })
}

/// One person of the organization, as the list shows them; `None` for no person of that id (a service principal
/// or a team is none).
///
/// # Errors
/// As [`list`].
pub async fn get(store: &Store, org_id: Uuid, id: Uuid) -> Result<Option<Person>, StoreError> {
    let (mut people, _) = read(store, org_id, None, Some(id), 1).await?;
    Ok(people.pop().map(|(_, p)| p))
}

async fn read(
    store: &Store,
    org_id: Uuid,
    after: Option<&After>,
    only: Option<Uuid>,
    size: u32,
) -> Result<(Vec<(String, Person)>, bool), StoreError> {
    let mut tx = store.organization(org_id).await?;
    let mut rows: Vec<PersonRow> = sqlx::query_as(PEOPLE)
        .bind(org_id)
        .bind(after.map(|a| a.name_key.as_str()))
        .bind(after.map(|a| a.id))
        .bind(i64::from(size) + 1)
        .bind(only)
        .fetch_all(&mut *tx)
        .await?;
    let size = usize::try_from(size).unwrap_or(usize::MAX);
    let more = rows.len() > size;
    rows.truncate(size);
    let ids: Vec<Uuid> = rows.iter().map(|r| r.0).collect();
    let teams: Vec<(Uuid, Uuid, String)> = sqlx::query_as(TEAMS)
        .bind(org_id)
        .bind(&ids)
        .fetch_all(&mut *tx)
        .await?;
    let workspaces = if ids.is_empty() {
        Vec::new()
    } else {
        live_workspaces(&mut tx, org_id).await?
    };
    tx.rollback().await?;

    let mut people = Vec::with_capacity(rows.len());
    for (id, name, name_key, email, state, needs_reset, version, created_at, last_sign_in_at) in
        rows
    {
        let state = match state.as_str() {
            "pending" => PersonState::Pending,
            "active" => PersonState::Active,
            "deactivated" => PersonState::Deactivated,
            other => return Err(StoreError::Schema(format!("principals.state `{other}`"))),
        };
        let teams = teams
            .iter()
            .filter(|(member, _, _)| *member == id)
            .map(|(_, team, team_name)| TeamRef {
                id: TeamId::from_uuid(*team),
                name: team_name.clone(),
            })
            .collect();
        people.push((
            name_key,
            Person {
                id: PersonId::from_uuid(id),
                name,
                email,
                state,
                needs_reset,
                version,
                created_at,
                last_sign_in_at,
                teams,
                workspaces: Vec::new(),
            },
        ));
    }
    for (member, role) in memberships(store, org_id, &workspaces, &ids).await? {
        if let Some((_, person)) = people.iter_mut().find(|(_, p)| p.id.as_uuid() == member) {
            person.workspaces.push(role);
        }
    }
    Ok((people, more))
}

/// The organization's live workspaces, by name fold, as [`memberships`] takes them; read in the caller's
/// organization transaction.
///
/// # Errors
/// The database.
pub(crate) async fn live_workspaces(
    conn: &mut sqlx::PgConnection,
    org_id: Uuid,
) -> Result<Vec<(Uuid, String)>, sqlx::Error> {
    sqlx::query_as(WORKSPACES)
        .bind(org_id)
        .fetch_all(&mut *conn)
        .await
}

/// The direct workspace memberships of `ids` (people, teams or service principals) in `workspaces` (id and name,
/// in the order the answer keeps), each with the strongest role bound to the member there (`member` for none):
/// one [`Store::workspace`] transaction per workspace (see the module doc), none when `ids` is empty.
///
/// # Errors
/// The database.
pub(crate) async fn memberships(
    store: &Store,
    org_id: Uuid,
    workspaces: &[(Uuid, String)],
    ids: &[Uuid],
) -> Result<Vec<(Uuid, WorkspaceRole)>, StoreError> {
    let mut found = Vec::new();
    if ids.is_empty() {
        return Ok(found);
    }
    for (workspace, workspace_name) in workspaces {
        let mut tx = store.workspace(org_id, *workspace).await?;
        let members: Vec<(Uuid, String)> = sqlx::query_as(MEMBERS)
            .bind(org_id)
            .bind(*workspace)
            .bind(ids)
            .fetch_all(&mut *tx)
            .await?;
        tx.rollback().await?;
        for (member, role) in members {
            found.push((
                member,
                WorkspaceRole {
                    id: WorkspaceId::from_uuid(*workspace),
                    name: workspace_name.clone(),
                    role,
                },
            ));
        }
    }
    Ok(found)
}
