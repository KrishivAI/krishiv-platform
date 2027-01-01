// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Changing one's own password (`POST /api/v1/me/credentials/password:change`, the `password:change` row):
//! `{current, new}` answers `204`.
//!
//! **[`change`]** hashes the new password before any transaction opens, then reads the person's password row in a
//! short transaction it ends before `current` is verified, so no connection, transaction or row lock waits on
//! argon2. The organization's `sign_in.methods` must take a password ([`ChangeError::PasswordSignInOff`],
//! `403 password_sign_in_off`, before the password is read); `current` is verified against the row read
//! ([`ChangeError::WrongPassword`], `400 wrong_password`, not `401`, which the console reads as signed out; a person
//! without a password gets the same answer after the same work, [`crate::credential::password::verify_unknown`]).
//! Then, in one transaction of the caller's organization, the methods are read again and the new hash replaces the
//! old only where the stored hash is still the one verified and the person still active (else
//! [`ChangeError::WrongPassword`], nothing changes); every other session of the person, every CLI token and any
//! sign-in waiting for its second step end, the person's live one-use link is used up, and the request's own session
//! stays. That transaction is answered open: the handler writes the audit record (`credential.update`) in it and
//! commits; a refusal drops it. It locks the person's row first, as an accept of the link does (`crate::accept`),
//! then reads that the request's own session is still there ([`ChangeError::SessionEnded`], `401`, nothing changes).
//!
//! A new password equal to the current one is taken: nothing is gained by refusing it, and the change still ends the
//! person's other sessions, as the page says.
//!
//! argon2 runs twice here (the new hash, the check), each under a hashing slot on the blocking pool. The rate
//! limit is not this crate's (see [`crate::auth`]).

use krishiv_platform_store::{Store, StoreError, TenantTx};
use krishiv_platform_types::{PlatformId as _, SessionId};
use uuid::Uuid;

use crate::credential::{CredentialError, password as pw};
use crate::sign_in::password_allowed;

/// The password changed, its transaction still open: the caller writes the audit record in it, then commits.
#[derive(Debug)]
pub struct Changed {
    /// The open transaction, scoped to the organization.
    pub tx: TenantTx,
    /// The password credential's id (the audit record's object).
    pub credential_id: Uuid,
    /// How many other sessions and CLI tokens ended.
    pub ended: u64,
}

/// Why the password was not changed. Nothing was written.
#[derive(Debug, thiserror::Error)]
pub enum ChangeError {
    /// The organization's `sign_in.methods` takes no password (`403 password_sign_in_off`).
    #[error("this organization signs in without a password")]
    PasswordSignInOff,
    /// `current` is not the person's password, or the person has none (`400 wrong_password`).
    #[error("the current password is wrong")]
    WrongPassword,
    /// The session that asked ended before the change held the person's row (`401`).
    #[error("the session has ended")]
    SessionEnded,
    /// The new password is refused (its length) or could not be hashed (`400`, or `500` for a hashing failure).
    #[error(transparent)]
    Credential(#[from] CredentialError),
    /// The store refused.
    #[error(transparent)]
    Store(#[from] StoreError),
}

impl From<sqlx::Error> for ChangeError {
    fn from(e: sqlx::Error) -> Self {
        Self::Store(StoreError::Database(e))
    }
}

/// Changes the password of `principal_id`, who presented the session `this_session`, in `org_id`.
///
/// # Errors
/// [`ChangeError`]; on any error the transaction is rolled back.
pub async fn change(
    store: &Store,
    org_id: Uuid,
    principal_id: Uuid,
    this_session: SessionId,
    current: &str,
    new: &str,
) -> Result<Changed, ChangeError> {
    pw::check_new(new)?;
    let phc_new = pw::hash_in_slot(new).await?;
    // A short read, ended before a hashing slot is asked for: no pooled connection, open transaction or row lock
    // waits on argon2 (Fable 585616e P2). The `UPDATE` below checks the row again.
    let row = {
        let mut tx = store.organization(org_id).await?;
        if !password_allowed(&mut tx, org_id).await? {
            return Err(ChangeError::PasswordSignInOff);
        }
        let row: Option<(Uuid, Vec<u8>)> = sqlx::query_as(
            "SELECT c.id, c.secret FROM credentials c \
             JOIN principals p ON p.org_id = c.org_id AND p.id = c.principal_id \
             WHERE c.org_id = $1 AND c.principal_id = $2 AND c.kind = 'password' \
               AND p.kind = 'person' AND p.state = 'active'",
        )
        .bind(org_id)
        .bind(principal_id)
        .fetch_optional(&mut *tx)
        .await?;
        tx.commit().await?;
        row
    };
    let Some((credential_id, stored)) = row else {
        pw::verify_unknown_in_slot(current).await?;
        return Err(ChangeError::WrongPassword);
    };
    if !pw::verify_in_slot(current, &String::from_utf8_lossy(&stored)).await? {
        return Err(ChangeError::WrongPassword);
    }
    let mut tx = store.organization(org_id).await?;
    if !password_allowed(&mut tx, org_id).await? {
        return Err(ChangeError::PasswordSignInOff);
    }
    // The person's row before the password's, the order in which an accept of their link locks them.
    sqlx::query("SELECT 1 FROM principals WHERE org_id = $1 AND id = $2 FOR NO KEY UPDATE")
        .bind(org_id)
        .bind(principal_id)
        .execute(&mut *tx)
        .await?;
    if !crate::session::held(&mut tx, org_id, principal_id, this_session).await? {
        return Err(ChangeError::SessionEnded);
    }
    // `secret = $4` and the person's state: a password changed, or a person deactivated, while argon2 ran is
    // refused as the wrong password, and nothing changes.
    let updated = sqlx::query(
        "UPDATE credentials c SET secret = $3 FROM principals p \
         WHERE c.org_id = $1 AND c.id = $2 AND c.secret = $4 \
           AND p.org_id = c.org_id AND p.id = c.principal_id AND p.kind = 'person' AND p.state = 'active'",
    )
    .bind(org_id)
    .bind(credential_id)
    .bind(phc_new.as_bytes())
    .bind(&stored)
    .execute(&mut *tx)
    .await?;
    if updated.rows_affected() != 1 {
        return Err(ChangeError::WrongPassword);
    }
    crate::invitation::void(&mut tx, org_id, principal_id).await?;
    let sessions =
        sqlx::query("DELETE FROM sessions WHERE org_id = $1 AND principal_id = $2 AND id <> $3")
            .bind(org_id)
            .bind(principal_id)
            .bind(this_session.as_uuid())
            .execute(&mut *tx)
            .await?;
    sqlx::query("DELETE FROM sign_in_steps WHERE org_id = $1 AND principal_id = $2")
        .bind(org_id)
        .bind(principal_id)
        .execute(&mut *tx)
        .await?;
    let cli = crate::token::end_cli(&mut tx, org_id, principal_id).await?;
    Ok(Changed {
        tx,
        credential_id,
        ended: sessions.rows_affected() + cli,
    })
}
