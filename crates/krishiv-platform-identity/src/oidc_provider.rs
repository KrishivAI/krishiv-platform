// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! The organization's OIDC providers (section 5 `oidc_providers`, section 6 `/org/oidc-providers`; ID1-4 part 1a):
//! the reads and changes behind [`crate::org::OIDC_PROVIDERS`] to [`crate::org::OIDC_PROVIDER_DELETE`]. Each works
//! in the caller's organization transaction, so the handler writes its audit record in the same one.
//!
//! **One provider per issuer** (the `oidc_providers_issuer` index): `oidc_subjects` is keyed by the issuer, so two
//! rows of one issuer would leave open which one a subject signs in with. A second is [`Refused::IssuerTaken`].
//! A deleted provider's subjects stay bound, so a provider made again for the same issuer finds its people.
//!
//! **An admin keeps a way in (section 6a rule 1a).** Under `oidc_only`, deleting or disabling a provider is
//! [`Refused::AdminsWouldLoseAccess`] when an active organization admin signs in through it today and through no
//! other enabled provider afterwards. An admin with no way in before the change does not refuse it (the change
//! takes nothing from them; the people page shows them as `needs_reset`). A subject counts only through an
//! enabled provider of its issuer, here and in [`crate::people`]'s `needs_reset`: a disabled or deleted provider's
//! subjects stay bound but are no way in. The organization's provider rows are locked first, so two changes
//! cannot each leave the other's provider the last.
//!
//! **The contract of the other writers of rule 1a** (not built yet): the `PUT` of `sign_in.methods` to
//! `oidc_only` takes the same lock (`SELECT ... FROM oidc_providers WHERE org_id = $1 ORDER BY id FOR UPDATE`)
//! before its check and counts a subject only through an enabled provider; with read-committed transactions,
//! whichever of it and a change here waits reads the other's commit in its next statement, so a provider delete
//! under the password setting and a `PUT oidc_only` cannot both go through on stale reads. A new `org_admin`
//! binding (`/org/role-bindings`) takes no way in away, so rule 1a does not cover it; the people page shows such
//! an admin as `needs_reset`.
//!
//! **The issuer** is an `https` address without a query, a fragment or user information, as OpenID Connect
//! Discovery 1.0 section 4 requires of the issuer it compares; one trailing `/` is kept as given, since the
//! provider's tokens name the issuer byte for byte.

use krishiv_platform_api::IfMatch;
use krishiv_platform_types::{OidcProviderId, PersonId, PlatformId as _};
use sqlx::PgConnection;
use uuid::Uuid;

use crate::org::{NewOidcProvider, OidcProvider, OidcProviderPatch};

/// The longest issuer, client id or secret reference, in bytes.
pub const MAX_FIELD_BYTES: usize = 2_048;

/// An organization admin a change would leave without a way in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdminRef {
    /// The admin.
    pub id: PersonId,
    /// Their name.
    pub name: String,
}

/// Why a change was not made; nothing was written.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Refused {
    /// No provider of that id in the organization (`404`).
    #[error("no such provider")]
    NotFound,
    /// `If-Match` names another version (`412`).
    #[error("the provider has another version")]
    StaleVersion,
    /// A field is not valid (`400`): the field's name and the problem.
    #[error("{field}: {problem}")]
    Invalid {
        /// The field.
        field: &'static str,
        /// What is wrong.
        problem: String,
    },
    /// The organization has a provider of this issuer (`409 issuer_taken`).
    #[error("the organization has a provider of this issuer")]
    IssuerTaken,
    /// Under `oidc_only`, these admins would have no way in (`409 admins_would_lose_access`).
    #[error("{} organization admins would have no way in", .0.len())]
    AdminsWouldLoseAccess(Vec<AdminRef>),
}

/// A row as the reads select it.
type Row = (Uuid, String, String, String, String, bool, bool, i64);

/// The columns of a [`Row`], as a literal (`sqlx` takes a `'static` statement).
macro_rules! columns {
    () => {
        "id, name, issuer, client_id, client_secret_ref, owns_email_domains, enabled, version"
    };
}

fn provider(row: Row) -> OidcProvider {
    let (id, name, issuer, client_id, client_secret_ref, owns_email_domains, enabled, version) =
        row;
    OidcProvider {
        id: OidcProviderId::from_uuid(id),
        name,
        issuer,
        client_id,
        client_secret_ref,
        owns_email_domains,
        enabled,
        version,
    }
}

/// One page of the organization's providers by name, then id, after `after` (the last item's name and id); the
/// second value is whether more follow. `size` is at least 1 (the handler's `PageSize`): with 0 the page is
/// empty and `more` is true whenever a provider follows.
///
/// # Errors
/// A database refusal.
pub async fn list(
    conn: &mut PgConnection,
    org_id: Uuid,
    after: Option<(&str, Uuid)>,
    size: u32,
) -> Result<(Vec<OidcProvider>, bool), sqlx::Error> {
    let mut rows: Vec<Row> = sqlx::query_as(concat!(
        "SELECT ",
        columns!(),
        " FROM oidc_providers WHERE org_id = $1 \
         AND ($2::text IS NULL OR (name, id) > ($2, $3)) ORDER BY name, id LIMIT $4"
    ))
    .bind(org_id)
    .bind(after.map(|(name, _)| name))
    .bind(after.map(|(_, id)| id))
    .bind(i64::from(size) + 1)
    .fetch_all(&mut *conn)
    .await?;
    let size = usize::try_from(size).unwrap_or(usize::MAX);
    let more = rows.len() > size;
    rows.truncate(size);
    Ok((rows.into_iter().map(provider).collect(), more))
}

/// One provider of the organization; `None` for no provider of that id.
///
/// # Errors
/// A database refusal.
pub async fn get(
    conn: &mut PgConnection,
    org_id: Uuid,
    id: OidcProviderId,
) -> Result<Option<OidcProvider>, sqlx::Error> {
    let row: Option<Row> = sqlx::query_as(concat!(
        "SELECT ",
        columns!(),
        " FROM oidc_providers WHERE org_id = $1 AND id = $2"
    ))
    .bind(org_id)
    .bind(id.as_uuid())
    .fetch_optional(&mut *conn)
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
    new: &NewOidcProvider,
) -> Result<Result<OidcProvider, Refused>, sqlx::Error> {
    let name = match crate::setup::valid_name("name", &new.name) {
        Ok(name) => name,
        Err(problem) => {
            return Ok(Err(Refused::Invalid {
                field: "name",
                problem,
            }));
        }
    };
    if let Err(refused) = valid_issuer(&new.issuer)
        .and_then(|()| valid_text("client_id", &new.client_id))
        .and_then(|()| valid_secret_ref(&new.client_secret_ref))
    {
        return Ok(Err(refused));
    }
    let id = OidcProviderId::from_uuid(Uuid::new_v4());
    let row: Option<Row> = sqlx::query_as(concat!(
        "INSERT INTO oidc_providers \
         (org_id, id, name, issuer, client_id, client_secret_ref, owns_email_domains) \
         VALUES ($1, $2, $3, $4, $5, $6, $7) ON CONFLICT (org_id, issuer) DO NOTHING RETURNING ",
        columns!(),
        ""
    ))
    .bind(org_id)
    .bind(id.as_uuid())
    .bind(&name)
    .bind(&new.issuer)
    .bind(&new.client_id)
    .bind(&new.client_secret_ref)
    .bind(new.owns_email_domains)
    .fetch_optional(&mut *conn)
    .await?;
    Ok(row.map(provider).ok_or(Refused::IssuerTaken))
}

/// Applies `patch` to a provider and answers it as changed. A patch that changes no field keeps the version.
///
/// # Errors
/// A database refusal.
pub async fn update(
    conn: &mut PgConnection,
    org_id: Uuid,
    id: OidcProviderId,
    if_match: &IfMatch,
    patch: &OidcProviderPatch,
) -> Result<Result<OidcProvider, Refused>, sqlx::Error> {
    Ok(update_changed(conn, org_id, id, if_match, patch)
        .await?
        .map(|(provider, _)| provider))
}

/// [`update`], and whether a field changed (a patch that changes none writes nothing, so it has no record).
///
/// # Errors
/// A database refusal.
pub async fn update_changed(
    conn: &mut PgConnection,
    org_id: Uuid,
    id: OidcProviderId,
    if_match: &IfMatch,
    patch: &OidcProviderPatch,
) -> Result<Result<(OidcProvider, bool), Refused>, sqlx::Error> {
    let name = match patch
        .name
        .as_deref()
        .map(|n| crate::setup::valid_name("name", n))
    {
        Some(Err(problem)) => {
            return Ok(Err(Refused::Invalid {
                field: "name",
                problem,
            }));
        }
        Some(Ok(name)) => Some(name),
        None => None,
    };
    if let Some(reference) = &patch.client_secret_ref
        && let Err(refused) = valid_secret_ref(reference)
    {
        return Ok(Err(refused));
    }
    let current = match locked(conn, org_id, id, if_match).await? {
        Ok(current) => current,
        Err(refused) => return Ok(Err(refused)),
    };
    if patch.enabled == Some(false) && current.enabled {
        let admins = losing_access(conn, org_id, id).await?;
        if !admins.is_empty() {
            return Ok(Err(Refused::AdminsWouldLoseAccess(admins)));
        }
    }
    let changed = name.as_ref().is_some_and(|n| *n != current.name)
        || patch
            .client_secret_ref
            .as_ref()
            .is_some_and(|r| *r != current.client_secret_ref)
        || patch
            .owns_email_domains
            .is_some_and(|o| o != current.owns_email_domains)
        || patch.enabled.is_some_and(|e| e != current.enabled);
    if !changed {
        return Ok(Ok((current, false)));
    }
    let row: Row = sqlx::query_as(concat!(
        "UPDATE oidc_providers SET name = coalesce($3, name), \
         client_secret_ref = coalesce($4, client_secret_ref), \
         owns_email_domains = coalesce($5, owns_email_domains), enabled = coalesce($6, enabled), \
         version = version + 1 WHERE org_id = $1 AND id = $2 RETURNING ",
        columns!(),
        ""
    ))
    .bind(org_id)
    .bind(id.as_uuid())
    .bind(name)
    .bind(patch.client_secret_ref.as_deref())
    .bind(patch.owns_email_domains)
    .bind(patch.enabled)
    .fetch_one(&mut *conn)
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
    id: OidcProviderId,
    if_match: &IfMatch,
) -> Result<Result<OidcProvider, Refused>, sqlx::Error> {
    let current = match locked(conn, org_id, id, if_match).await? {
        Ok(current) => current,
        Err(refused) => return Ok(Err(refused)),
    };
    if current.enabled {
        let admins = losing_access(conn, org_id, id).await?;
        if !admins.is_empty() {
            return Ok(Err(Refused::AdminsWouldLoseAccess(admins)));
        }
    }
    sqlx::query("DELETE FROM oidc_providers WHERE org_id = $1 AND id = $2")
        .bind(org_id)
        .bind(id.as_uuid())
        .execute(&mut *conn)
        .await?;
    Ok(Ok(current))
}

/// Locks every provider row of the organization (in id order, so two changes wait rather than deadlock) and
/// answers the one of `id`, its version checked against `if_match`.
async fn locked(
    conn: &mut PgConnection,
    org_id: Uuid,
    id: OidcProviderId,
    if_match: &IfMatch,
) -> Result<Result<OidcProvider, Refused>, sqlx::Error> {
    let rows: Vec<Row> = sqlx::query_as(concat!(
        "SELECT ",
        columns!(),
        " FROM oidc_providers WHERE org_id = $1 ORDER BY id FOR UPDATE"
    ))
    .bind(org_id)
    .fetch_all(&mut *conn)
    .await?;
    let Some(current) = rows.into_iter().map(provider).find(|p| p.id == id) else {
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

/// Under `oidc_only`, the active organization admins who sign in through provider `id` today and through no other
/// enabled provider; empty under any other setting. The caller holds the provider rows' locks.
async fn losing_access(
    conn: &mut PgConnection,
    org_id: Uuid,
    id: OidcProviderId,
) -> Result<Vec<AdminRef>, sqlx::Error> {
    if crate::sign_in::methods(conn, org_id).await? != "oidc_only" {
        return Ok(Vec::new());
    }
    let rows: Vec<(Uuid, String)> = sqlx::query_as(
        "SELECT p.id, p.name FROM principals p \
         JOIN org_role_bindings b ON b.org_id = p.org_id AND b.principal_id = p.id AND b.role = 'org_admin' \
         WHERE p.org_id = $1 AND p.kind = 'person' AND p.state = 'active' \
           AND EXISTS (SELECT 1 FROM oidc_subjects s JOIN oidc_providers o \
                         ON o.org_id = s.org_id AND o.issuer = s.issuer \
                       WHERE s.org_id = p.org_id AND s.principal_id = p.id AND o.id = $2 AND o.enabled) \
           AND NOT EXISTS (SELECT 1 FROM oidc_subjects s JOIN oidc_providers o \
                             ON o.org_id = s.org_id AND o.issuer = s.issuer \
                           WHERE s.org_id = p.org_id AND s.principal_id = p.id AND o.id <> $2 AND o.enabled) \
         ORDER BY p.name_key, p.id",
    )
    .bind(org_id)
    .bind(id.as_uuid())
    .fetch_all(&mut *conn)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(id, name)| AdminRef {
            id: PersonId::from_uuid(id),
            name,
        })
        .collect())
}

fn valid_text(field: &'static str, value: &str) -> Result<(), Refused> {
    if value.is_empty()
        || value.len() > MAX_FIELD_BYTES
        || value.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(Refused::Invalid {
            field,
            problem: format!(
                "{field} is 1 to {MAX_FIELD_BYTES} bytes without spaces or control characters"
            ),
        });
    }
    Ok(())
}

/// A `client_secret_ref` an organization's admin may write: a name in the organization's own namespace
/// ([`crate::secret_ref`]), never a path or another variable of `platformd`.
fn valid_secret_ref(reference: &str) -> Result<(), Refused> {
    crate::secret_ref::parse(reference)
        .map(|_| ())
        .map_err(|e| Refused::Invalid {
            field: "client_secret_ref",
            problem: e.to_string(),
        })
}

fn valid_issuer(issuer: &str) -> Result<(), Refused> {
    valid_text("issuer", issuer)?;
    let invalid = |problem: &str| Refused::Invalid {
        field: "issuer",
        problem: problem.to_owned(),
    };
    let Some(rest) = issuer.strip_prefix("https://") else {
        return Err(invalid("the issuer starts with `https://`"));
    };
    if issuer.contains(['?', '#']) {
        return Err(invalid("the issuer has no query and no fragment"));
    }
    let host = rest.split('/').next().unwrap_or_default();
    if host.is_empty() || host.contains('@') {
        return Err(invalid("the issuer names a host and no user information"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_issuer_is_an_https_address_with_a_host_and_nothing_after_the_path() {
        assert_eq!(valid_issuer("https://login.example.com"), Ok(()));
        assert_eq!(valid_issuer("https://login.example.com/realms/a/"), Ok(()));
        for bad in [
            "",
            "http://login.example.com",
            "https://",
            "https:///path",
            "https://user@login.example.com",
            "https://login.example.com/?a=b",
            "https://login.example.com/#f",
            "https://login.example.com/ a",
            "login.example.com",
        ] {
            assert!(
                matches!(
                    valid_issuer(bad),
                    Err(Refused::Invalid {
                        field: "issuer",
                        ..
                    })
                ),
                "{bad}"
            );
        }
    }

    #[test]
    fn a_client_id_or_reference_is_one_word_of_bounded_length() {
        assert_eq!(valid_text("client_id", "abc-123"), Ok(()));
        assert!(valid_text("client_id", "").is_err());
        assert!(valid_text("client_id", "a b").is_err());
        assert!(valid_text("client_id", "a\u{7}").is_err());
        assert!(valid_text("client_id", &"a".repeat(MAX_FIELD_BYTES)).is_ok());
        assert!(valid_text("client_id", &"a".repeat(MAX_FIELD_BYTES + 1)).is_err());
    }
}
