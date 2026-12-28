// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The start check of the install's roots: a wrong key file must stop the start, not split the store.
//!
//! Each install-level root has one row, a wrap of a fixed label. A root that does not open its row is not the one
//! the organization keys were wrapped by. Roots of single organizations have no row: their failure is that
//! organization's error at its next read, never the install's.

use krishiv_platform_ext::{Key32, RootKey, RootKeyError, RootKeyRef, Wrapped};
use krishiv_platform_store::Store;
use uuid::Uuid;

use crate::aad;
use crate::error::{SecretError, root_cause};
use crate::keys::Secrets;

/// What a check row wraps. No secret: only that it opens, and to this, says anything.
const LABEL: [u8; 32] = *b"krishiv root key check, format 1";

/// The install's id, which the associated data of organization keys and root checks name. The migration writes it, so
/// it is there before the install has an organization.
///
/// # Errors
/// The database, or a row that is not an id.
pub async fn install_id(store: &Store) -> Result<Uuid, SecretError> {
    let mut tx = store.cross_organization().await?;
    let id: Option<String> =
        sqlx::query_scalar("SELECT value FROM install_settings WHERE key = 'secrets.install_id'")
            .fetch_optional(&mut *tx)
            .await?;
    tx.commit().await?;
    id.and_then(|id| Uuid::parse_str(&id).ok())
        .ok_or(SecretError::BadRow("install id"))
}

/// The refs of the root keys with a stored check: the install used each, and may have keys under it.
///
/// # Errors
/// The database.
pub async fn checked_roots(store: &Store) -> Result<Vec<String>, SecretError> {
    let mut tx = store.cross_organization().await?;
    let refs = sqlx::query_scalar("SELECT root_key_ref FROM root_key_checks ORDER BY root_key_ref")
        .fetch_all(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(refs)
}

impl<R: RootKey> Secrets<R> {
    /// Opens every stored check, then writes one for each of `roots` (the install-level refs configured now) that
    /// has none. Nothing is written when a stored one fails.
    ///
    /// # Errors
    /// [`SecretError::RootKeyMismatch`] when a root does not open its check (the start is refused),
    /// [`SecretError::RootKeyUnavailable`] when it did not answer, or the database.
    pub async fn check_roots(&self, roots: &[RootKeyRef]) -> Result<(), SecretError> {
        let mut tx = self.store.cross_organization().await?;
        let rows: Vec<(String, Vec<u8>)> = sqlx::query_as(
            "SELECT root_key_ref, wrapped FROM root_key_checks ORDER BY root_key_ref",
        )
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        for (key_ref, wrapped) in &rows {
            self.open_check(key_ref, wrapped.clone()).await?;
        }
        let missing: Vec<&RootKeyRef> = roots
            .iter()
            .filter(|root| !rows.iter().any(|(known, _)| known == root.as_str()))
            .collect();
        if missing.is_empty() {
            return Ok(());
        }
        self.write_checks(&missing, &rows).await
    }

    async fn open_check(&self, key_ref: &str, wrapped: Vec<u8>) -> Result<(), SecretError> {
        let root = RootKeyRef::parse(key_ref).ok_or(SecretError::BadRow("root key ref"))?;
        let bound = aad::root_check(self.install, key_ref);
        let opened = self
            .root
            .unwrap(&root, &bound, &Wrapped::new(wrapped))
            .await
            .map_err(|e| check_error(key_ref, &e))?;
        if opened.expose() == &LABEL {
            Ok(())
        } else {
            Err(SecretError::RootKeyMismatch(key_ref.to_owned()))
        }
    }

    async fn write_checks(
        &self,
        missing: &[&RootKeyRef],
        opened: &[(String, Vec<u8>)],
    ) -> Result<(), SecretError> {
        let mut checks = Vec::with_capacity(missing.len());
        for root in missing {
            let bound = aad::root_check(self.install, root.as_str());
            let wrapped = self
                .root
                .wrap(root, &bound, &Key32::from_bytes(LABEL))
                .await
                .map_err(|e| check_error(root.as_str(), &e))?;
            checks.push((root.as_str(), wrapped));
        }
        let mut tx = self.store.cross_organization().await?;
        // Processes that start at the same time, perhaps with other files (each file has a ref of its own), write one
        // at a time: the later one has to open what the earlier one wrote, and writes nothing when it cannot.
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('root_key_checks', 0))")
            .execute(&mut *tx)
            .await?;
        let rows: Vec<(String, Vec<u8>)> = sqlx::query_as(
            "SELECT root_key_ref, wrapped FROM root_key_checks ORDER BY root_key_ref",
        )
        .fetch_all(&mut *tx)
        .await?;
        for (key_ref, wrapped) in &rows {
            if !opened.iter().any(|(known, _)| known == key_ref) {
                self.open_check(key_ref, wrapped.clone()).await?;
            }
        }
        for (key_ref, wrapped) in checks {
            sqlx::query(
                "INSERT INTO root_key_checks (root_key_ref, wrapped) VALUES ($1, $2) ON CONFLICT DO NOTHING",
            )
            .bind(key_ref)
            .bind(wrapped.as_bytes())
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(())
    }
}

fn check_error(key_ref: &str, error: &RootKeyError) -> SecretError {
    tracing::error!(cause = %root_cause(error), "a root key failed its check");
    match error {
        RootKeyError::NotOpened { .. } => SecretError::RootKeyMismatch(key_ref.to_owned()),
        RootKeyError::Unavailable { .. } | RootKeyError::Refused { .. } => {
            SecretError::RootKeyUnavailable(key_ref.to_owned())
        }
    }
}
