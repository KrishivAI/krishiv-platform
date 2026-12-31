// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The organization's providers of added sign-in methods (`sign_in_providers`), beside the OIDC providers of
//! [`crate::oidc_provider`], whose rules hold here too: one provider per issuer of a method, `If-Match`, and an
//! organization admin keeps a way in under `oidc_only`, which means "through a provider" of any method. The two
//! modules share the locks ([`ways_in::lock_providers`]) and the check, so a change in one table sees the other.
//!
//! The row has what every method needs. What only one method needs, it keeps in its own table under the provider's id.
//!
//! **Its people** are rows of `oidc_subjects` with the issuer [`subject_issuer`] gives, `<method>:<issuer>`. A deleted
//! provider's subjects stay bound. A provider of a method this program does not have
//! ([`krishiv_platform_store::Store::with_sign_in_methods`]) can be read and changed, and is no way in.

use krishiv_platform_api::IfMatch;
use krishiv_platform_store::ways_in;
use krishiv_platform_types::{PersonId, PlatformId as _, SignInProviderId};
use sqlx::PgConnection;
use uuid::Uuid;

use crate::oidc_provider::{AdminRef, Refused, valid_text};

/// A provider of an added sign-in method.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignInProvider {
    /// The provider's id.
    pub id: SignInProviderId,
    /// The method's name in this program.
    pub method: String,
    /// The provider's own name for itself, unique in the organization and method.
    pub issuer: String,
    /// The name people see.
    pub name: String,
    /// Whether the provider owns its email domains.
    pub owns_email_domains: bool,
    /// Whether people can sign in through it.
    pub enabled: bool,
    /// The version `If-Match` names.
    pub version: i64,
}

/// A provider to add.
#[derive(Debug, Clone)]
pub struct NewSignInProvider<'a> {
    /// The method, a name [`ways_in::valid_method`] takes.
    pub method: &'a str,
    /// The issuer: 1 to 2,048 bytes without spaces or control characters.
    pub issuer: &'a str,
    /// The name people see.
    pub name: &'a str,
    /// Whether the provider owns its email domains.
    pub owns_email_domains: bool,
}

/// A change to a provider; `None` keeps the field. The method and the issuer never change.
#[derive(Debug, Clone, Copy, Default)]
pub struct SignInProviderPatch<'a> {
    /// The name people see.
    pub name: Option<&'a str>,
    /// Whether the provider owns its email domains.
    pub owns_email_domains: Option<bool>,
    /// Whether people can sign in through it.
    pub enabled: Option<bool>,
}

/// The issuer in `oidc_subjects` of the people of a provider.
#[must_use]
pub fn subject_issuer(method: &str, issuer: &str) -> String {
    format!("{method}:{issuer}")
}

/// A row as the reads select it.
type Row = (Uuid, String, String, String, bool, bool, i64);

/// The columns of a [`Row`], as a literal (`sqlx` takes a `'static` statement).
macro_rules! columns {
    () => {
        "id, method, issuer, name, owns_email_domains, enabled, version"
    };
}

fn provider(row: Row) -> SignInProvider {
    let (id, method, issuer, name, owns_email_domains, enabled, version) = row;
    SignInProvider {
        id: SignInProviderId::from_uuid(id),
        method,
        issuer,
        name,
        owns_email_domains,
        enabled,
        version,
    }
}

/// The organization's providers of `method`, by name, then id.
///
/// # Errors
/// A database refusal.
pub async fn list(
    conn: &mut PgConnection,
    org_id: Uuid,
    method: &str,
) -> Result<Vec<SignInProvider>, sqlx::Error> {
    let rows: Vec<Row> = sqlx::query_as(concat!(
        "SELECT ",
        columns!(),
        " FROM sign_in_providers WHERE org_id = $1 AND method = $2 ORDER BY name, id"
    ))
    .bind(org_id)
    .bind(method)
    .fetch_all(conn)
    .await?;
    Ok(rows.into_iter().map(provider).collect())
}

/// One provider of the organization; `None` for no provider of that id.
///
/// # Errors
/// A database refusal.
pub async fn get(
    conn: &mut PgConnection,
    org_id: Uuid,
    id: SignInProviderId,
) -> Result<Option<SignInProvider>, sqlx::Error> {
    let row: Option<Row> = sqlx::query_as(concat!(
        "SELECT ",
        columns!(),
        " FROM sign_in_providers WHERE org_id = $1 AND id = $2"
    ))
    .bind(org_id)
    .bind(id.as_uuid())
    .fetch_optional(conn)
    .await?;
    Ok(row.map(provider))
}

/// Adds a provider, enabled.
///
/// # Errors
/// A database refusal.
pub async fn create(
    conn: &mut PgConnection,
    org_id: Uuid,
    new: &NewSignInProvider<'_>,
) -> Result<Result<SignInProvider, Refused>, sqlx::Error> {
    if !ways_in::valid_method(new.method) {
        return Ok(Err(Refused::Invalid {
            field: "method",
            problem: "no added sign-in method can have this name".to_owned(),
        }));
    }
    let name = match valid_name(new.name) {
        Ok(name) => name,
        Err(refused) => return Ok(Err(refused)),
    };
    if let Err(refused) = valid_text("issuer", new.issuer) {
        return Ok(Err(refused));
    }
    let row: Option<Row> = sqlx::query_as(concat!(
        "INSERT INTO sign_in_providers (org_id, id, method, issuer, name, owns_email_domains) \
         VALUES ($1, $2, $3, $4, $5, $6) ON CONFLICT (org_id, method, issuer) DO NOTHING RETURNING ",
        columns!(),
        ""
    ))
    .bind(org_id)
    .bind(Uuid::new_v4())
    .bind(new.method)
    .bind(new.issuer)
    .bind(&name)
    .bind(new.owns_email_domains)
    .fetch_optional(conn)
    .await?;
    Ok(row.map(provider).ok_or(Refused::IssuerTaken))
}

/// Applies `patch` to a provider and answers it as changed, and whether a field changed: a patch that changes none
/// writes nothing and keeps the version, so it has no audit record.
///
/// # Errors
/// A database refusal.
pub async fn update(
    conn: &mut PgConnection,
    org_id: Uuid,
    id: SignInProviderId,
    if_match: &IfMatch,
    patch: &SignInProviderPatch<'_>,
) -> Result<Result<(SignInProvider, bool), Refused>, sqlx::Error> {
    let name = match patch.name.map(valid_name).transpose() {
        Ok(name) => name,
        Err(refused) => return Ok(Err(refused)),
    };
    let current = match locked(conn, org_id, id, if_match).await? {
        Ok(current) => current,
        Err(refused) => return Ok(Err(refused)),
    };
    if patch.enabled == Some(false) && current.enabled {
        let admins = losing_access(conn, org_id, id.as_uuid()).await?;
        if !admins.is_empty() {
            return Ok(Err(Refused::AdminsWouldLoseAccess(admins)));
        }
    }
    let changed = name.as_ref().is_some_and(|n| *n != current.name)
        || patch
            .owns_email_domains
            .is_some_and(|o| o != current.owns_email_domains)
        || patch.enabled.is_some_and(|e| e != current.enabled);
    if !changed {
        return Ok(Ok((current, false)));
    }
    let row: Row = sqlx::query_as(concat!(
        "UPDATE sign_in_providers SET name = coalesce($3, name), \
         owns_email_domains = coalesce($4, owns_email_domains), enabled = coalesce($5, enabled), \
         version = version + 1 WHERE org_id = $1 AND id = $2 RETURNING ",
        columns!(),
        ""
    ))
    .bind(org_id)
    .bind(id.as_uuid())
    .bind(name)
    .bind(patch.owns_email_domains)
    .bind(patch.enabled)
    .fetch_one(conn)
    .await?;
    Ok(Ok((provider(row), true)))
}

/// Deletes a provider and answers it as it was; its subjects stay bound.
///
/// # Errors
/// A database refusal.
pub async fn delete(
    conn: &mut PgConnection,
    org_id: Uuid,
    id: SignInProviderId,
    if_match: &IfMatch,
) -> Result<Result<SignInProvider, Refused>, sqlx::Error> {
    let current = match locked(conn, org_id, id, if_match).await? {
        Ok(current) => current,
        Err(refused) => return Ok(Err(refused)),
    };
    if current.enabled {
        let admins = losing_access(conn, org_id, id.as_uuid()).await?;
        if !admins.is_empty() {
            return Ok(Err(Refused::AdminsWouldLoseAccess(admins)));
        }
    }
    sqlx::query("DELETE FROM sign_in_providers WHERE org_id = $1 AND id = $2")
        .bind(org_id)
        .bind(id.as_uuid())
        .execute(conn)
        .await?;
    Ok(Ok(current))
}

/// Takes the locks of [`ways_in::lock_providers`] and answers the one of `id`, its version
/// checked against `if_match`.
async fn locked(
    conn: &mut PgConnection,
    org_id: Uuid,
    id: SignInProviderId,
    if_match: &IfMatch,
) -> Result<Result<SignInProvider, Refused>, sqlx::Error> {
    ways_in::lock_providers(conn, org_id).await?;
    let Some(current) = get(conn, org_id, id).await? else {
        return Ok(Err(Refused::NotFound));
    };
    if if_match
        .check(u64::try_from(current.version).unwrap_or_default())
        .is_err()
    {
        return Ok(Err(Refused::StaleVersion));
    }
    Ok(Ok(current))
}

/// Under `oidc_only`, the active organization admins who sign in through provider `id` today, of whichever table, and
/// through no other enabled provider; empty under any other setting. The caller holds the organization's advisory lock
/// and the provider rows' locks ([`ways_in::lock_providers`]).
pub(crate) async fn losing_access(
    conn: &mut PgConnection,
    org_id: Uuid,
    id: Uuid,
) -> Result<Vec<AdminRef>, sqlx::Error> {
    if crate::sign_in::methods(conn, org_id).await? != "oidc_only" {
        return Ok(Vec::new());
    }
    let rows: Vec<(Uuid, String)> = sqlx::query_as(
        "SELECT p.id, p.name FROM principals p \
         JOIN org_role_bindings b ON b.org_id = p.org_id AND b.principal_id = p.id AND b.role = 'org_admin' \
         CROSS JOIN LATERAL ( \
             SELECT bool_or(v.id = $2) AS this, bool_or(v.id <> $2) AS other \
             FROM oidc_subjects s JOIN enabled_sign_in_providers v \
               ON v.org_id = s.org_id AND v.subject_issuer = s.issuer \
             WHERE s.org_id = p.org_id AND s.principal_id = p.id) way \
         WHERE p.org_id = $1 AND p.kind = 'person' AND p.state = 'active' AND way.this AND NOT way.other \
         ORDER BY p.name_key, p.id",
    )
    .bind(org_id)
    .bind(id)
    .fetch_all(conn)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(id, name)| AdminRef {
            id: PersonId::from_uuid(id),
            name,
        })
        .collect())
}

fn valid_name(name: &str) -> Result<String, Refused> {
    crate::setup::valid_name("name", name).map_err(|problem| Refused::Invalid {
        field: "name",
        problem,
    })
}
