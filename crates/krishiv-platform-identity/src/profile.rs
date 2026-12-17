// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The read and the write behind `GET /api/v1/me` and `PATCH /api/v1/me`: the caller's [`Me`], and the merge
//! patch of their own theme, name and time zone.
//!
//! **Who.** A person, a service principal or an agent: a team never signs in, and a deactivated principal has no
//! live session or token, so both read as `None` (`404` to the handler, which a live caller never meets).
//!
//! **The patch.** A person changes their own name (folded into `name_key` as every name is); a service principal's
//! or an agent's name is an admin's to change ([`MeError::NameAdminOnly`]). The time zone is checked against the
//! database server's zone list (`pg_timezone_names`), the list `AT TIME ZONE` takes, so a name accepted here is one
//! the server can show times in. `If-Match` is checked against the row read `FOR UPDATE` in the same transaction;
//! a patch of no field changes nothing and keeps the version. [`update`] works in the caller's transaction, so the
//! handler ([`crate::own`]) writes the `me.update` record with the change.

use krishiv_platform_api::IfMatch;
use krishiv_platform_store::{Store, StoreError};
use krishiv_platform_types::names::name_key;
use krishiv_platform_types::{PersonId, PlatformId as _, ServicePrincipalId};
use sqlx::PgConnection;
use uuid::Uuid;

use crate::me::{Me, MePatch, Theme};
use crate::setup::valid_name;
use crate::time_zone_names::is_listed;
use crate::token::DEFAULT_MAX_DAYS;

/// The longest time zone name the column takes, in characters.
pub const MAX_TIME_ZONE_CHARS: usize = 64;

/// Why a patch changed nothing.
#[derive(Debug, thiserror::Error)]
pub enum MeError {
    /// A service principal's or an agent's name (`403 name_admin_only`).
    #[error("a service principal's name is changed by an organization admin")]
    NameAdminOnly,
    /// A time zone the server does not know (`400 time_zone`).
    #[error("`{0}` is not a time zone name, such as `Asia/Kolkata`")]
    TimeZone(String),
    /// A field's value is refused (`400 invalid_request`): an empty or too long name, a time zone on a principal that
    /// is not a person.
    #[error("{field}: {problem}")]
    Invalid {
        /// The patch's field.
        field: &'static str,
        /// What is wrong with it.
        problem: String,
    },
    /// `If-Match` named another version (`412`).
    #[error("the caller changed since the version the request names")]
    StaleVersion,
    /// The store refused.
    #[error(transparent)]
    Store(#[from] StoreError),
}

impl From<sqlx::Error> for MeError {
    fn from(e: sqlx::Error) -> Self {
        Self::Store(StoreError::Database(e))
    }
}

/// One row of [`ME`].
type MeRow = (
    String,
    String,
    Option<String>,
    String,
    Option<String>,
    bool,
    i32,
    i64,
);

/// The caller with whether they are an organization admin and the organization's `token.max_days` (`$3` its
/// default).
const ME: &str = concat!(
    "\
SELECT p.kind, p.name, p.email, p.theme, p.time_zone, \
       EXISTS (SELECT 1 FROM org_role_bindings b \
               WHERE b.org_id = p.org_id AND b.principal_id = p.id AND b.role = 'org_admin'), \
       coalesce(",
    crate::common::org_setting_text!("token.max_days"),
    "::int, $3), \
       p.version \
FROM principals p \
WHERE p.org_id = $1 AND p.id = $2 AND p.kind <> 'team' AND p.state <> 'deactivated'"
);

/// The caller `principal_id` of organization `org_id`; `None` for a team, a deactivated or an unknown principal.
///
/// # Errors
/// [`StoreError`] when the store refuses.
pub async fn get(
    store: &Store,
    org_id: Uuid,
    principal_id: Uuid,
) -> Result<Option<Me>, StoreError> {
    let mut tx = store.organization(org_id).await?;
    let me = read(&mut tx, org_id, principal_id).await?;
    tx.rollback().await?;
    Ok(me)
}

/// Applies `patch` to the caller `principal_id` in the organization transaction `conn` and answers the caller as
/// changed, and whether a row was written (a patch of no field writes none); `None` as for [`get`]. The caller
/// commits; a refusal has written nothing.
///
/// # Errors
/// [`MeError::Invalid`] for a name that is empty or too long or a time zone on a principal that is not a person, [`MeError::TimeZone`] for an unknown zone,
/// [`MeError::NameAdminOnly`] for a name on a principal that is not a person, [`MeError::StaleVersion`] when
/// `if_match` names another version, [`MeError::Store`] when the store refuses.
pub async fn update(
    conn: &mut PgConnection,
    org_id: Uuid,
    principal_id: Uuid,
    if_match: &IfMatch,
    patch: &MePatch,
) -> Result<Option<(Me, bool)>, MeError> {
    let name = patch
        .name
        .as_deref()
        .map(|n| valid_name("name", n))
        .transpose()
        .map_err(|problem| MeError::Invalid {
            field: "name",
            problem,
        })?;
    if let Some(Some(zone)) = &patch.time_zone
        && (zone.is_empty()
            || zone.chars().count() > MAX_TIME_ZONE_CHARS
            // Postgres takes no NUL in a text: without this the zone query fails (`500`).
            || zone.chars().any(char::is_control))
    {
        return Err(MeError::TimeZone(zone.clone()));
    }

    let row: Option<(String, i64)> = sqlx::query_as(
        "SELECT kind, version FROM principals \
         WHERE org_id = $1 AND id = $2 AND kind <> 'team' AND state <> 'deactivated' FOR UPDATE",
    )
    .bind(org_id)
    .bind(principal_id)
    .fetch_optional(&mut *conn)
    .await?;
    let Some((kind, version)) = row else {
        return Ok(None);
    };
    if name.is_some() && kind != "person" {
        return Err(MeError::NameAdminOnly);
    }
    if matches!(patch.time_zone, Some(Some(_))) && kind != "person" {
        return Err(MeError::Invalid {
            field: "time_zone",
            problem: "only a person has a time zone".to_owned(),
        });
    }
    if if_match
        .check(u64::try_from(version).unwrap_or_default())
        .is_err()
    {
        return Err(MeError::StaleVersion);
    }
    // A listed name is taken without asking Postgres: the schema publishes the list (`time_zone_names`).
    if let Some(Some(zone)) = &patch.time_zone
        && !is_listed(zone)
    {
        let known: bool =
            sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM pg_timezone_names WHERE name = $1)")
                .bind(zone)
                .fetch_one(&mut *conn)
                .await?;
        if !known {
            return Err(MeError::TimeZone(zone.clone()));
        }
    }

    let wrote = patch.theme.is_some() || name.is_some() || patch.time_zone.is_some();
    if wrote {
        sqlx::query(
            "UPDATE principals SET theme = coalesce($3, theme), name = coalesce($4, name), \
                 name_key = coalesce($5, name_key), \
                 time_zone = CASE WHEN $6 THEN $7 ELSE time_zone END, version = version + 1 \
             WHERE org_id = $1 AND id = $2",
        )
        .bind(org_id)
        .bind(principal_id)
        .bind(patch.theme.map(theme_str))
        .bind(name.as_deref())
        .bind(name.as_deref().map(name_key))
        .bind(patch.time_zone.is_some())
        .bind(patch.time_zone.clone().flatten())
        .execute(&mut *conn)
        .await?;
    }
    let me = read(conn, org_id, principal_id).await?;
    Ok(me.map(|me| (me, wrote)))
}

async fn read(
    conn: &mut PgConnection,
    org_id: Uuid,
    principal_id: Uuid,
) -> Result<Option<Me>, StoreError> {
    let row: Option<MeRow> = sqlx::query_as(ME)
        .bind(org_id)
        .bind(principal_id)
        .bind(DEFAULT_MAX_DAYS)
        .fetch_optional(conn)
        .await?;
    Ok(row.map(
        |(kind, name, email, theme, time_zone, organization_admin, max_days, version)| Me {
            id: if kind == "person" {
                PersonId::from_uuid(principal_id).to_string()
            } else {
                ServicePrincipalId::from_uuid(principal_id).to_string()
            },
            name,
            email,
            theme: match theme.as_str() {
                "light" => Theme::Light,
                "dark" => Theme::Dark,
                _ => Theme::System,
            },
            time_zone,
            organization_admin,
            max_token_lifetime_days: u16::try_from(max_days.clamp(1, 365)).unwrap_or(365),
            version,
        },
    ))
}

fn theme_str(theme: Theme) -> &'static str {
    match theme {
        Theme::System => "system",
        Theme::Light => "light",
        Theme::Dark => "dark",
    }
}
