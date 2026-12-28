// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The token a registered compute reports its queries with (`compute_report_tokens`).
//!
//! It proves one thing: which compute sent a report. It signs nobody in, names no person and opens no other route.
//! The text has the form of [`krishiv_platform_types::opaque`] and is shown once; the store keeps its hash.

use krishiv_platform_types::{Secret, opaque};
use sha2::{Digest as _, Sha256};
use uuid::Uuid;

use crate::{Store, StoreError};

/// The prefix of every report token.
pub const PREFIX: &str = "krpt";

/// Set before the hashed text, so that no other secret of the platform has a report token's hash.
const DOMAIN: &[u8] = b"krishiv.report-token.v1\0";

/// What a live token proves.
#[derive(Debug, Clone, Copy, PartialEq, Eq, sqlx::FromRow)]
pub struct Found {
    /// The organization.
    pub org_id: Uuid,
    /// The workspace.
    pub workspace_id: Uuid,
    /// The compute that reports.
    pub compute_id: Uuid,
    /// The token's id.
    pub token_id: Uuid,
}

/// A fresh token of the organization: its text and the hash to store.
///
/// # Errors
/// The operating system has no random bytes.
pub fn fresh(org_id: Uuid) -> Result<(Secret, [u8; 32]), StoreError> {
    let mut bytes = [0_u8; 32];
    getrandom::fill(&mut bytes)
        .map_err(|e| StoreError::Schema(format!("no randomness for a report token: {e}")))?;
    let text = opaque::compose(PREFIX, org_id, &bytes);
    let hash = digest(text.expose());
    Ok((text, hash))
}

/// The hash of a token's text; `None` for text that has not a report token's form, which no row can match.
#[must_use]
pub fn hash_of(text: &str) -> Option<[u8; 32]> {
    opaque::split(PREFIX, text).map(|_| digest(text))
}

fn digest(text: &str) -> [u8; 32] {
    Sha256::new()
        .chain_update(DOMAIN)
        .chain_update(text)
        .finalize()
        .into()
}

impl Store {
    /// The compute of the live token with this hash. `None` for an unknown, revoked or expired one, and for one whose
    /// compute is deleted or not a registered one: the caller cannot tell them apart.
    ///
    /// # Errors
    /// The database refused the connection or the read.
    pub async fn report_token(&self, hash: &[u8; 32]) -> Result<Option<Found>, StoreError> {
        let mut tx = self.app_pool().begin().await?;
        let found = sqlx::query_as(
            "SELECT org_id, workspace_id, compute_id, token_id FROM compute_report_token_find($1)",
        )
        .bind(hash.as_slice())
        .fetch_optional(&mut *tx)
        .await?;
        tx.rollback().await?;
        Ok(found)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fresh_token_has_the_hash_of_its_text() -> Result<(), StoreError> {
        let org = Uuid::from_u128(7);
        let (text, hash) = fresh(org)?;
        assert_eq!(hash_of(text.expose()), Some(hash));
        assert_eq!(
            opaque::split(PREFIX, text.expose()).map(|(org, _)| org),
            Some(org)
        );
        let (other, _) = fresh(org)?;
        assert_ne!(text.expose(), other.expose());
        assert_eq!(
            hash_of(&text.expose().replacen(PREFIX, "kpat", 1)),
            None,
            "another secret's prefix"
        );
        assert_eq!(hash_of(""), None);
        Ok(())
    }
}
