// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The team that an object's cost belongs to: which team a request may give a job or a compute, and what the
//! workspace's two settings say about an object that has none.
//!
//! - **`owner_team.default`** is the team of an object that is created without one; `null` for none.
//! - **`owner_team.required`** says that an object must have a team. Then a request that would leave none gets the
//!   default, and is refused where there is no default.
//!
//! **When it is checked.** Only a create and a change that names the team ask here
//! ([`for_create`], [`for_change`]). Nothing else looks at the settings, so an object without a team keeps running and
//! can be edited after the setting is turned on.
//!
//! **Who may give a team.** Its members and the admins of the workspace: nobody charges a team they are not in. The
//! default needs no membership, and taking a team away needs only the right to edit the object.
//!
//! **Locks.** The row of the team that is given stays locked until the transaction ends, so a delete of the team waits
//! and then finds the object. The foreign key of the object says only that the id is a principal's; the kind is
//! checked here.

use sqlx::PgConnection;
use uuid::Uuid;

use crate::settings;

/// Who gives a team.
#[derive(Debug, Clone, Copy)]
pub struct Giver {
    /// The organization.
    pub org: Uuid,
    /// The principal that asks.
    pub principal: Uuid,
    /// Whether the principal is an admin of the transaction's workspace.
    pub admin: bool,
}

/// Why a request does not get its team.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refused {
    /// The organization has no team of that id.
    NotATeam,
    /// The caller is neither in the team nor an admin of the workspace.
    NotAMember,
    /// The workspace wants a team, the request leaves none, and there is no default.
    Required,
}

/// Whether the organization has the team. Its row is locked against a delete until the transaction ends.
///
/// # Errors
/// The database's.
pub async fn lock_team(
    conn: &mut PgConnection,
    org: Uuid,
    team: Uuid,
) -> Result<bool, sqlx::Error> {
    let found: Option<Uuid> = sqlx::query_scalar(
        "SELECT id FROM principals WHERE org_id = $1 AND id = $2 AND kind = 'team' FOR KEY SHARE",
    )
    .bind(org)
    .bind(team)
    .fetch_optional(conn)
    .await?;
    Ok(found.is_some())
}

/// The team of an object that is created in the transaction's workspace: the `asked` one, else the default.
///
/// # Errors
/// The database's.
pub async fn for_create(
    conn: &mut PgConnection,
    giver: Giver,
    asked: Option<Uuid>,
) -> Result<Result<Option<Uuid>, Refused>, sqlx::Error> {
    if let Some(team) = asked {
        return given(conn, giver, team).await;
    }
    match default_team(conn, giver.org).await? {
        Some(team) => Ok(Ok(Some(team))),
        None if settings::owner_team_required(conn).await? => Ok(Err(Refused::Required)),
        None => Ok(Ok(None)),
    }
}

/// The team of an object after a change that names it: the `asked` one, or none for `None` unless the workspace wants
/// a team; then the default.
///
/// # Errors
/// The database's.
pub async fn for_change(
    conn: &mut PgConnection,
    giver: Giver,
    asked: Option<Uuid>,
) -> Result<Result<Option<Uuid>, Refused>, sqlx::Error> {
    if let Some(team) = asked {
        return given(conn, giver, team).await;
    }
    if !settings::owner_team_required(conn).await? {
        return Ok(Ok(None));
    }
    let default = default_team(conn, giver.org).await?;
    Ok(default.map(Some).ok_or(Refused::Required))
}

/// The team that a request names, when the caller may give it.
async fn given(
    conn: &mut PgConnection,
    giver: Giver,
    team: Uuid,
) -> Result<Result<Option<Uuid>, Refused>, sqlx::Error> {
    if !lock_team(conn, giver.org, team).await? {
        return Ok(Err(Refused::NotATeam));
    }
    let may = giver.admin || is_member(conn, giver.org, team, giver.principal).await?;
    Ok(if may {
        Ok(Some(team))
    } else {
        Err(Refused::NotAMember)
    })
}

/// The workspace's default, locked. A default whose team is gone counts as none: the delete of a team refuses while a
/// live workspace names it and clears the default of a deleted one, so that is a setting written past the routes.
async fn default_team(conn: &mut PgConnection, org: Uuid) -> Result<Option<Uuid>, sqlx::Error> {
    let Some(team) = settings::owner_team_default(conn).await? else {
        return Ok(None);
    };
    Ok(lock_team(conn, org, team).await?.then_some(team))
}

async fn is_member(
    conn: &mut PgConnection,
    org: Uuid,
    team: Uuid,
    principal: Uuid,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT FROM team_members WHERE org_id = $1 AND team_id = $2 AND principal_id = $3)",
    )
    .bind(org)
    .bind(team)
    .bind(principal)
    .fetch_one(conn)
    .await
}
