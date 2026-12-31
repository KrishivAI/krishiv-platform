// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The credentials a person signs in with: a password's argon2id hash ([`password`]), passkeys ([`passkey`]) and
//! the ten recovery codes ([`recovery`]); the one-time code's check follows. No clock of their own: the handlers
//! (ID1-1 part 3, ID1-3) pass the time in. [`password`] is pure; [`recovery`] also writes its rows of
//! `credentials` in the caller's transaction. [`list`] is the security page's read, [`delete`] its delete,
//! [`rename`] its rename.

pub mod passkey;
pub mod password;
pub mod recovery;
pub mod totp;

use krishiv_platform_store::ways_in;
use krishiv_platform_types::{CredentialId, PlatformId as _};
use sqlx::PgConnection;
use uuid::Uuid;

use crate::me::{Credential, CredentialKind, Credentials};

/// Why a credential could not be made or read.
#[derive(Debug, thiserror::Error)]
pub enum CredentialError {
    /// A password longer than [`password::MAX_PASSWORD_BYTES`].
    #[error("the password is longer than {max} bytes", max = password::MAX_PASSWORD_BYTES)]
    PasswordTooLong,
    /// A new password shorter than [`password::MIN_PASSWORD_CHARS`] characters.
    #[error("the password is shorter than {min} characters", min = password::MIN_PASSWORD_CHARS)]
    PasswordTooShort,
    /// A new password with nothing but white space.
    #[error("the password is only spaces")]
    PasswordBlank,
    /// The hash function refused its input or parameters.
    #[error("hashing failed: {0}")]
    Hash(String),
    /// The operating system's random source failed.
    #[error("no random bytes: {0}")]
    Random(String),
    /// The database refused.
    #[error(transparent)]
    Store(#[from] sqlx::Error),
}

/// `n` random bytes from the operating system.
pub(crate) fn random_bytes<const N: usize>() -> Result<[u8; N], CredentialError> {
    let mut bytes = [0_u8; N];
    getrandom::fill(&mut bytes).map_err(|e| CredentialError::Random(e.to_string()))?;
    Ok(bytes)
}

/// A `credentials` row as [`list`] reads it: id, kind, name, recovery codes left, added, last used.
type CredentialRow = (
    Uuid,
    String,
    Option<String>,
    Option<i64>,
    String,
    Option<String>,
);

/// `GET /api/v1/me/credentials`: the person's credentials, never a secret, a key or a hash. Passwords first, then
/// passkeys, the one-time code and the recovery codes, each kind oldest first. The ten recovery codes are one
/// item whose `remaining` counts the codes not used yet (a used code's row is deleted); its id is the id of the
/// set's first live row, so it can change as codes are used. No recovery item when every code is used. Not paged:
/// a person has a handful of credentials.
///
/// # Errors
/// A database refusal as [`CredentialError::Store`].
pub async fn list(
    conn: &mut PgConnection,
    org_id: Uuid,
    principal_id: Uuid,
) -> Result<Credentials, CredentialError> {
    let rows: Vec<CredentialRow> = sqlx::query_as(
        "SELECT id, kind, name, remaining, \
                to_char(created_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"'), \
                to_char(last_used_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') \
         FROM ( \
             SELECT id, kind, name, NULL::bigint AS remaining, created_at, last_used_at \
             FROM credentials \
             WHERE org_id = $1 AND principal_id = $2 AND kind <> 'recovery' \
             UNION ALL \
             SELECT (array_agg(id ORDER BY created_at, id))[1], 'recovery', NULL, count(*), \
                    min(created_at), max(last_used_at) \
             FROM credentials \
             WHERE org_id = $1 AND principal_id = $2 AND kind = 'recovery' \
             HAVING count(*) > 0 \
         ) AS c \
         ORDER BY CASE kind WHEN 'password' THEN 0 WHEN 'passkey' THEN 1 WHEN 'totp' THEN 2 ELSE 3 END, \
                  created_at, id",
    )
    .bind(org_id)
    .bind(principal_id)
    .fetch_all(&mut *conn)
    .await?;
    let items = rows
        .into_iter()
        .filter_map(|(id, kind, name, remaining, created_at, last_used_at)| {
            let kind = match kind.as_str() {
                "password" => CredentialKind::Password,
                "passkey" => CredentialKind::Passkey,
                "totp" => CredentialKind::Totp,
                "recovery" => CredentialKind::Recovery,
                _ => return None,
            };
            Some(Credential {
                id: CredentialId::from_uuid(id),
                kind,
                name,
                remaining: remaining.map(|n| u32::try_from(n).unwrap_or(u32::MAX)),
                created_at,
                last_used_at,
            })
        })
        .collect();
    Ok(Credentials { items })
}

/// Why [`delete`] deleted nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeleteRefused {
    /// No credential of the caller has the id (`404`).
    NotFound,
    /// The delete would leave the person no way in that the organization's `sign_in.methods` accepts (section 6a
    /// rule 1a, `409 last_second_step`).
    LastSecondStep,
    /// The request presented a token, not a console session (`403 session_required`; [`crate::Presented`]).
    SessionRequired,
}

/// `DELETE /api/v1/me/credentials/{credential}`: deletes one of the caller's credentials in the caller's
/// transaction and answers its kind (the audit record's object). The recovery item's id ([`list`]) deletes the
/// whole set of recovery codes.
///
/// **Section 6a rule 1a.** The person's credential rows are locked first, so two deletes cannot each leave the
/// other's credential the last. A delete is refused when afterwards the person would have no way in that the
/// setting accepts (the people page's `needs_reset` test): under `password_and_second_step` a passkey, or a
/// password and a one-time code; under `passkey_only` a passkey; under `oidc_only` the provider, which no delete
/// here touches. Recovery codes never count, so deleting them is never refused. A person inside the enrolment
/// window with only a password cannot delete it either. Only a console session deletes one: a token is
/// [`DeleteRefused::SessionRequired`].
///
/// # Errors
/// A database refusal as [`CredentialError::Store`].
pub async fn delete(
    conn: &mut PgConnection,
    org_id: Uuid,
    principal_id: Uuid,
    presented: crate::Presented,
    id: CredentialId,
) -> Result<Result<CredentialKind, DeleteRefused>, CredentialError> {
    if let crate::Presented::Token(_) = presented {
        return Ok(Err(DeleteRefused::SessionRequired));
    }
    let rows: Vec<(Uuid, String)> = sqlx::query_as(
        "SELECT id, kind FROM credentials WHERE org_id = $1 AND principal_id = $2 ORDER BY id FOR UPDATE",
    )
    .bind(org_id)
    .bind(principal_id)
    .fetch_all(&mut *conn)
    .await?;
    let Some(target) = rows
        .iter()
        .find(|(row, _)| *row == id.as_uuid())
        .map(|(_, kind)| kind.clone())
    else {
        return Ok(Err(DeleteRefused::NotFound));
    };
    let kind = match target.as_str() {
        "password" => CredentialKind::Password,
        "passkey" => CredentialKind::Passkey,
        "totp" => CredentialKind::Totp,
        "recovery" => CredentialKind::Recovery,
        other => {
            return Err(CredentialError::Store(sqlx::Error::Decode(
                format!("credentials kind `{other}`").into(),
            )));
        }
    };
    if kind != CredentialKind::Recovery {
        let left = |k: &str| {
            rows.iter()
                .any(|(row, kind)| kind == k && *row != id.as_uuid())
        };
        let way_in = match crate::sign_in::methods(conn, org_id).await?.as_str() {
            "passkey_only" => left("passkey"),
            "oidc_only" => true,
            _ => {
                let allowed = ways_in::allowed(conn, org_id).await?;
                (allowed.passkey && left("passkey"))
                    || (allowed.totp && left("password") && left("totp"))
            }
        };
        if !way_in {
            return Ok(Err(DeleteRefused::LastSecondStep));
        }
    }
    sqlx::query(
        "DELETE FROM credentials WHERE org_id = $1 AND principal_id = $2 \
         AND (id = $3 OR ($4 AND kind = 'recovery'))",
    )
    .bind(org_id)
    .bind(principal_id)
    .bind(id.as_uuid())
    .bind(kind == CredentialKind::Recovery)
    .execute(&mut *conn)
    .await?;
    Ok(Ok(kind))
}

/// Why [`rename`] renamed nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RenameRefused {
    /// No credential of the caller has the id (`404`).
    NotFound,
    /// The credential is a password or the recovery codes, which carry no name (`400 not_renamable`).
    NotRenamable,
    /// The name breaks setup's name rule (`400 name`); the text says why.
    Name(String),
    /// The request presented a token, not a console session (`403 session_required`; [`crate::Presented`]).
    SessionRequired,
}

/// `POST /api/v1/me/credentials/{credential}:rename`: names one of the caller's passkeys or their one-time code
/// app, in the caller's transaction, and answers the credential as [`list`] shows it. The name follows setup's
/// rule (trimmed, NFC, 1 to 255 characters, no control character); two credentials may share a name. Only a
/// console session renames one: a token is [`RenameRefused::SessionRequired`], so a leaked token cannot relabel
/// the person's passkeys to hide one it did not make.
///
/// # Errors
/// A database refusal as [`CredentialError::Store`].
pub async fn rename(
    conn: &mut PgConnection,
    org_id: Uuid,
    principal_id: Uuid,
    presented: crate::Presented,
    id: CredentialId,
    name: &str,
) -> Result<Result<Credential, RenameRefused>, CredentialError> {
    if let crate::Presented::Token(_) = presented {
        return Ok(Err(RenameRefused::SessionRequired));
    }
    let name = match crate::setup::valid_name("name", name) {
        Ok(name) => name,
        Err(why) => return Ok(Err(RenameRefused::Name(why))),
    };
    let kind: Option<String> = sqlx::query_scalar(
        "SELECT kind FROM credentials WHERE org_id = $1 AND principal_id = $2 AND id = $3 FOR UPDATE",
    )
    .bind(org_id)
    .bind(principal_id)
    .bind(id.as_uuid())
    .fetch_optional(&mut *conn)
    .await?;
    let kind = match kind.as_deref() {
        None => return Ok(Err(RenameRefused::NotFound)),
        Some("passkey") => CredentialKind::Passkey,
        Some("totp") => CredentialKind::Totp,
        Some(_) => return Ok(Err(RenameRefused::NotRenamable)),
    };
    let (created_at, last_used_at): (String, Option<String>) = sqlx::query_as(
        "UPDATE credentials SET name = $4 WHERE org_id = $1 AND principal_id = $2 AND id = $3 \
         RETURNING to_char(created_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"'), \
                   to_char(last_used_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"')",
    )
    .bind(org_id)
    .bind(principal_id)
    .bind(id.as_uuid())
    .bind(&name)
    .fetch_one(&mut *conn)
    .await?;
    Ok(Ok(Credential {
        id,
        kind,
        name: Some(name),
        remaining: None,
        created_at,
        last_used_at,
    }))
}
