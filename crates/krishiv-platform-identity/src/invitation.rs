// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Invitation and reset codes (the table `invitations` and the routes
//! `/auth/invitations/{code}`, `:reinvite` and `:reset-credentials`; ID1-5): making one, voiding the earlier one,
//! and `GET /api/v1/auth/invitations/{code}` ([`auth::INVITATION`]).
//!
//! **The code** is an opaque secret of [`crate::opaque`]'s form with prefix [`PREFIX`] (`kinv`): the organization's
//! id in the text says which organization's rows to look in, so the public read opens that organization's
//! transaction and nothing else. The table keeps only [`hash`], a SHA-256 under this module's own domain, so a code
//! never matches a token's or a session's hash. An invitation is good 7 days ([`INVITE_LIFETIME`]), a reset 24 hours
//! ([`RESET_LIFETIME`]), and each once; the code is shown once, in the change's answer, as [`OneUseCode`] with the
//! console's page `<origin>/invite/<code>` (the origin is the console's, [`AuthApi`]'s, which may be `http://`).
//!
//! **One live row a person** (index `invitations_live`): `issue` first marks the person's live row used, in the
//! same transaction, so a second add, a reinvite or a second reset voids the earlier code.
//!
//! **The read** answers the same `404` for an unknown, malformed, used and expired code, and for one whose person
//! is no longer in the state the code is for (`pending` for an invitation, `active` for a reset), so the answer
//! tells nothing about which codes existed. It is public and limited per client address
//! ([`crate::throttle`]'s per-peer limit, as the other public sign-in routes).

use std::net::SocketAddr;

use axum::Extension;
use axum::extract::connect_info::ConnectInfo;
use axum::extract::rejection::PathRejection;
use axum::extract::{Path, State};
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Response};
use krishiv_platform_api::{ApiJson, HttpError};
use krishiv_platform_store::{Store, StoreError, ways_in};
use krishiv_platform_types::{ApiError, Secret};
use sha2::Digest as _;
use sqlx::PgConnection;
use uuid::Uuid;

use crate::auth::{self, Invitation, InvitationPurpose, InvitedWorkspace};
use crate::oidc_sign_in::sign_in_methods;
use crate::org::{EmailResult, OneUseCode};
use crate::routes::{AuthApi, Caller, internal, store_failure};

/// The prefix of a code's text.
pub const PREFIX: &str = "kinv";

/// How long an invitation is good, as a Postgres interval.
pub const INVITE_LIFETIME: &str = "7 days";

/// How long the code of a reset is good, as a Postgres interval: it replaces credentials of an account in use, and an
/// admin can make another at once.
pub const RESET_LIFETIME: &str = "24 hours";

/// The hash's domain: no other secret's hash shares it.
const DOMAIN: &[u8] = b"krishiv invitation code v1\0";

/// The stored value of a code's text.
#[must_use]
pub fn hash(text: &str) -> [u8; 32] {
    let mut digest = sha2::Sha256::new();
    digest.update(DOMAIN);
    digest.update(text.as_bytes());
    digest.finalize().into()
}

/// A fresh code for the organization.
///
/// # Errors
/// [`HttpError`] `500` when the operating system has no random bytes.
pub(crate) fn generate(org_id: Uuid) -> Result<Secret, HttpError> {
    crate::opaque::generate(PREFIX, org_id)
        .map_err(|_| internal("the operating system gave no random bytes"))
}

/// The console page that takes `code`.
#[must_use]
pub fn page(origin: &str, code: &Secret) -> Secret {
    Secret::new(format!("{origin}/invite/{}", code.expose()))
}

/// Stores `code` for the principal as a code of `purpose`, good [`INVITE_LIFETIME`] or [`RESET_LIFETIME`], after
/// voiding the principal's live code and ending their sessions, which an earlier code may have opened; in
/// `conn`'s organization transaction, which holds the principal's row. The answer is the code as the admin sees it once.
///
/// # Errors
/// The database.
pub(crate) async fn issue(
    conn: &mut PgConnection,
    org_id: Uuid,
    principal_id: Uuid,
    invited_by: Uuid,
    purpose: InvitationPurpose,
    code: Secret,
    origin: &str,
) -> Result<OneUseCode, sqlx::Error> {
    void(conn, org_id, principal_id).await?;
    sqlx::query("DELETE FROM sessions WHERE org_id = $1 AND principal_id = $2")
        .bind(org_id)
        .bind(principal_id)
        .execute(&mut *conn)
        .await?;
    let (kind, lifetime) = match purpose {
        InvitationPurpose::Invite => ("invite", INVITE_LIFETIME),
        InvitationPurpose::Reset => ("reset", RESET_LIFETIME),
    };
    let expires_at: String = sqlx::query_scalar(
        "INSERT INTO invitations (org_id, hash, kind, principal_id, invited_by, expires_at) \
         VALUES ($1, $2, $3, $4, $5, clock_timestamp() + $6::interval) \
         RETURNING to_char(expires_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"')",
    )
    .bind(org_id)
    .bind(hash(code.expose()).as_slice())
    .bind(kind)
    .bind(principal_id)
    .bind(invited_by)
    .bind(lifetime)
    .fetch_one(&mut *conn)
    .await?;
    let url = page(origin, &code);
    Ok(OneUseCode {
        code,
        url,
        expires_at,
        // The caller sends it once this is committed ([`crate::org_mail::send_code`]).
        email: EmailResult::not_configured(),
    })
}

/// Marks the principal's live code used, if there is one; in `conn`'s organization transaction.
///
/// # Errors
/// The database.
pub(crate) async fn void(
    conn: &mut PgConnection,
    org_id: Uuid,
    principal_id: Uuid,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE invitations SET used_at = clock_timestamp() \
         WHERE org_id = $1 AND principal_id = $2 AND used_at IS NULL",
    )
    .bind(org_id)
    .bind(principal_id)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// Marks the live codes of every reset of only a second step used: the `reset` codes of people who still have their
/// password, which such a code asks for. For a change to sign-in methods without passwords; in `conn`'s organization
/// transaction.
///
/// # Errors
/// The database.
pub(crate) async fn void_second_step(
    conn: &mut PgConnection,
    org_id: Uuid,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE invitations i SET used_at = clock_timestamp() \
         WHERE i.org_id = $1 AND i.kind = 'reset' AND i.used_at IS NULL \
           AND EXISTS (SELECT 1 FROM credentials c WHERE c.org_id = i.org_id \
                       AND c.principal_id = i.principal_id AND c.kind = 'password')",
    )
    .bind(org_id)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// `a***@example.com`: the address's first character and its domain; `***` for text with no `@`.
#[must_use]
pub fn mask(email: &str) -> String {
    match email.split_once('@') {
        Some((local, domain)) => {
            let first = local.chars().next().map(String::from).unwrap_or_default();
            format!("{first}***@{domain}")
        }
        None => "***".to_owned(),
    }
}

/// The live code's row: kind, organization name, inviter name, address, `expires_at`, the person.
type Row = (String, String, String, String, String, Uuid);

/// The invitation `text` names, as its page shows it; `None` for an unknown, malformed, used or expired code, or
/// one whose person is no longer in the state the code is for (the module doc). `passkeys` is whether the install
/// has a passkey relying party, `apps` whether it can seal an authenticator app's seed (`sign_in_methods`).
///
/// # Errors
/// The database.
pub async fn find(
    store: &Store,
    text: &str,
    passkeys: bool,
    apps: bool,
) -> Result<Option<Invitation>, StoreError> {
    let Some((org_id, _)) = crate::opaque::split(PREFIX, text) else {
        return Ok(None);
    };
    let mut tx = store.organization(org_id).await?;
    let row: Option<Row> = sqlx::query_as(
        "SELECT i.kind, o.name, coalesce(b.name, ''), p.email, \
                to_char(i.expires_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"'), p.id \
         FROM invitations i \
         JOIN principals p ON p.org_id = i.org_id AND p.id = i.principal_id AND p.kind = 'person' \
         JOIN organizations o ON o.id = i.org_id \
         LEFT JOIN principals b ON b.org_id = i.org_id AND b.id = i.invited_by \
         WHERE i.org_id = $1 AND i.hash = $2 AND i.used_at IS NULL AND i.expires_at > clock_timestamp() \
           AND p.state = CASE i.kind WHEN 'invite' THEN 'pending' ELSE 'active' END",
    )
    .bind(org_id)
    .bind(hash(text).as_slice())
    .fetch_optional(&mut *tx)
    .await?;
    let Some((kind, organization, inviter, email, expires_at, person)) = row else {
        tx.rollback().await?;
        return Ok(None);
    };
    let methods = sign_in_methods(&mut tx, org_id, passkeys, apps).await?;
    // The same test `accept` applies: a reset keeps a password the person still has.
    let keeps_password = kind == "reset"
        && crate::accept::password_of(&mut tx, org_id, person)
            .await?
            .is_some();
    let passwords = ways_in::methods(&mut tx, org_id).await? == ways_in::DEFAULT_METHODS;
    tx.rollback().await?;
    // Nobody can give that password where no password signs in: `accept` refuses the code too.
    if keeps_password && !passwords {
        return Ok(None);
    }
    let purpose = if kind == "reset" {
        InvitationPurpose::Reset
    } else {
        InvitationPurpose::Invite
    };
    // A reset adds the person to nothing; an invitation shows the workspaces an admin added them to since.
    let workspaces = match purpose {
        InvitationPurpose::Reset => Vec::new(),
        InvitationPurpose::Invite => crate::people::get(store, org_id, person)
            .await?
            .map(|p| p.workspaces)
            .unwrap_or_default()
            .into_iter()
            .map(|w| InvitedWorkspace {
                name: w.name,
                role: w.role,
            })
            .collect(),
    };
    Ok(Some(Invitation {
        purpose,
        keeps_password,
        organization,
        inviter,
        email: mask(&email),
        expires_at,
        methods,
        workspaces,
    }))
}

/// `GET /api/v1/auth/invitations/{code}`: limited per client address first, then one `404` for every code that
/// does not work.
pub(crate) async fn get(
    State(api): State<AuthApi>,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    path: Result<Path<String>, PathRejection>,
) -> Result<Response, HttpError> {
    let from = Caller::of(&headers, peer);
    if let Err(refused) = api.limits().peer(auth::INVITATION.path, from.address) {
        return Ok(refused.into_response());
    }
    let Ok(Path(code)) = path else {
        return Err(HttpError(ApiError::not_found()));
    };
    find(
        api.store(),
        &code,
        api.passkeys().is_some(),
        api.seed_sealer().is_some(),
    )
    .await
    .map_err(|e| store_failure(&e))?
    .map(|found| ApiJson(found).into_response())
    .ok_or_else(|| HttpError(ApiError::not_found()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mask_keeps_the_first_character_and_the_domain() {
        assert_eq!(mask("ada@example.com"), "a***@example.com");
        assert_eq!(mask("@example.com"), "***@example.com");
        assert_eq!(mask("no-at"), "***");
        assert_eq!(mask("élan@x.org"), "é***@x.org");
    }

    #[test]
    fn a_code_hash_is_not_a_token_hash() {
        let text = "kinv_x";
        assert_ne!(hash(text), crate::token::hash(text));
    }

    #[test]
    fn the_page_is_the_console_route() {
        let code = Secret::new("kinv_a_b".to_owned());
        assert_eq!(
            page("https://console.example", &code).expose(),
            "https://console.example/invite/kinv_a_b"
        );
    }
}
