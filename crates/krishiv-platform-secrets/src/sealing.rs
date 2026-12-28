// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Sealing values that other tables keep: a TOTP seed, a webhook's signing secret.
//!
//! [`Secrets::seal`] counts in a transaction of its own, committed before it returns: the bytes it gives out are
//! counted even when the caller rolls back or stores them later, so their key is never retired under them. A
//! caller with a transaction open would hold two connections at once; it seals first.

use krishiv_platform_ext::RootKey;
use krishiv_platform_types::log::Cause;
use uuid::Uuid;

use crate::aad;
use crate::envelope;
use crate::error::{Level, SecretError};
use crate::keys::{Secrets, TRIES, count_in};
use crate::seal::{Purpose, Sealed};
use crate::store::check_len;
use crate::value::SecretValue;

impl<R: RootKey> Secrets<R> {
    /// Seals `value` for `purpose` and its `fields`; only the same purpose and fields open it. Not to be called
    /// inside an open transaction.
    ///
    /// # Errors
    /// [`SecretError::SealFields`], [`SecretError::EmptyValue`], [`SecretError::TooLarge`], the root's failures,
    /// [`SecretError::KeyContention`], or the database.
    pub async fn seal(
        &self,
        organization: Uuid,
        purpose: Purpose,
        fields: &[&[u8]],
        value: &SecretValue,
    ) -> Result<Sealed, SecretError> {
        purpose.check(fields)?;
        check_len(value)?;
        let data_key = envelope::random_key()?;
        let bound = aad::sealed_value(organization, purpose, fields);
        let encrypted = envelope::encrypt(&data_key, &bound, value.expose())?;
        for _ in 0..TRIES {
            let active = self.ensure_active(organization).await?;
            let bound = aad::sealed_data_key(organization, purpose, fields, active.version);
            let wrapped = envelope::wrap_data_key(&active.key, &bound, &data_key)?;
            let mut tx = self.store.organization(organization).await?;
            if count_in(&mut tx, &active, 1, 1).await? {
                tx.commit().await?;
                return Ok(Sealed::assemble(active.version, &wrapped, &encrypted));
            }
        }
        Err(SecretError::KeyContention(organization))
    }

    /// Opens what [`Secrets::seal`] made for the same organization, purpose and fields.
    ///
    /// # Errors
    /// [`SecretError::SealFields`]; [`SecretError::Unreadable`] for bytes of another place or changed ones; the
    /// root's failures; the database.
    pub async fn open(
        &self,
        organization: Uuid,
        purpose: Purpose,
        fields: &[&[u8]],
        sealed: &Sealed,
    ) -> Result<SecretValue, SecretError> {
        purpose.check(fields)?;
        let version = sealed.org_key_version();
        let (wrapped, value) = sealed.parts().ok_or(SecretError::SealedUnreadable)?;
        let key = self.load_key(organization, version).await?;
        let failed = |level: Level| {
            let cause = Cause::new("organization ")
                .plain(&organization.to_string())
                .words(", ")
                .words(purpose.label())
                .words(", key version ")
                .plain(&version.to_string())
                .words(", at the ")
                .words(level.name());
            tracing::error!(cause = %cause, "KRISHIV_SECRET_UNREADABLE: a sealed value did not open");
            SecretError::Unreadable {
                subject: organization,
                version: u64::try_from(version).unwrap_or_default(),
                level,
            }
        };
        let bound = aad::sealed_data_key(organization, purpose, fields, version);
        let data_key = envelope::unwrap_data_key(&key, &bound, &wrapped)
            .ok_or_else(|| failed(Level::DataKey))?;
        let bound = aad::sealed_value(organization, purpose, fields);
        envelope::decrypt(&data_key, &value.nonce, &bound, value.ct)
            .map(SecretValue::from_zeroizing)
            .ok_or_else(|| failed(Level::Value))
    }
}
