// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Writing and reading a workspace's secrets.
//!
//! A write runs in the caller's transaction with a key taken before it ([`Secrets::ensure_active`]). A read
//! ([`Secrets::resolve`]) opens and ends its own transaction before it asks the root for a key.

use krishiv_platform_ext::RootKey;
use krishiv_platform_store::TenantTx;
use krishiv_platform_types::log::Cause;
use sqlx::PgConnection;
use uuid::Uuid;

use crate::aad::{self, SecretRow};
use crate::envelope::{self, WrappedDataKey};
use crate::error::{Level, SecretError};
use crate::keys::{ActiveKey, Secrets, count_in};
use crate::seal::{NONCE_LEN, WRAPPED_KEY_LEN};
use crate::value::{MAX_VALUE_LEN, SecretValue};

/// What a secret may be used for. It is part of what a value is sealed to: it changes only with a new value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Binding {
    /// Any value.
    Generic,
    /// A git credential, sent to this host only.
    GitCredential {
        /// The host.
        host: String,
    },
}

impl Binding {
    /// The kind as the tables name it.
    #[must_use]
    pub const fn kind(&self) -> &'static str {
        match self {
            Self::Generic => "generic",
            Self::GitCredential { .. } => "git_credential",
        }
    }

    /// The host of a git credential.
    #[must_use]
    pub fn host(&self) -> Option<&str> {
        match self {
            Self::Generic => None,
            Self::GitCredential { host } => Some(host),
        }
    }
}

/// The secret a write is about, and who writes.
#[derive(Debug, Clone, Copy)]
pub struct SecretId {
    /// The workspace, of the active key's organization.
    pub workspace: Uuid,
    /// The secret's catalog object.
    pub secret: Uuid,
    /// The principal that writes.
    pub by: Uuid,
}

/// Writes the first version of a secret whose catalog object the same transaction made. `false`: the
/// organization's key was replaced meanwhile and nothing is written; roll back, take the key again
/// ([`Secrets::ensure_active`]) and start over.
///
/// # Errors
/// [`SecretError::EmptyValue`], [`SecretError::TooLarge`], or the database.
pub async fn insert_secret(
    tx: &mut TenantTx,
    active: &ActiveKey,
    id: SecretId,
    binding: &Binding,
    value: &SecretValue,
) -> Result<bool, SecretError> {
    let row = row_of(active, id, 1);
    let sealed = SealedVersion::new(active, &row, binding, value)?;
    if !count_in(tx, active, 1, 0).await? {
        return Ok(false);
    }
    sqlx::query(
        "INSERT INTO secrets (org_id, workspace_id, object_id, secret_kind, host, current_version, created_by) \
         VALUES ($1, $2, $3, $4, $5, 1, $6)",
    )
    .bind(row.organization)
    .bind(row.workspace)
    .bind(row.secret)
    .bind(binding.kind())
    .bind(binding.host())
    .bind(id.by)
    .execute(&mut **tx)
    .await?;
    sealed.insert(tx, active, &row, 1, binding, id.by).await?;
    Ok(true)
}

/// Locks a secret and tells the number of its next version: above the current one and above one that waits, so a number
/// never names two values that are there one after the other.
async fn next_version(
    tx: &mut TenantTx,
    active: &ActiveKey,
    id: SecretId,
) -> Result<i64, SecretError> {
    let current: i64 = sqlx::query_scalar(
        "SELECT current_version FROM secrets WHERE org_id = $1 AND workspace_id = $2 AND object_id = $3 FOR UPDATE",
    )
    .bind(active.organization)
    .bind(id.workspace)
    .bind(id.secret)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or(SecretError::NotFound(id.secret))?;
    // A statement of its own: it sees what the transaction that held the lock before did.
    let last: Option<i64> = sqlx::query_scalar(
        "SELECT max(version) FROM secret_versions WHERE org_id = $1 AND workspace_id = $2 AND secret_id = $3",
    )
    .bind(active.organization)
    .bind(id.workspace)
    .bind(id.secret)
    .fetch_one(&mut **tx)
    .await?;
    last.unwrap_or(current)
        .max(current)
        .checked_add(1)
        .ok_or(SecretError::BadRow("secret version"))
}

/// Stores a new value beside the current one, as a version that waits: every read by the secret alone still gets the
/// current value, and only [`Secrets::resolve_version`] gets this one. Whoever stored it later makes it the current
/// version or deletes it; [`rotate_secret`] deletes it too. The binding must be the secret's own. `None`: the
/// organization's key was replaced meanwhile, as for [`insert_secret`]. Otherwise the version's number.
///
/// # Errors
/// As [`rotate_secret`].
pub async fn insert_waiting_version(
    tx: &mut TenantTx,
    active: &ActiveKey,
    id: SecretId,
    binding: &Binding,
    value: &SecretValue,
) -> Result<Option<i64>, SecretError> {
    let next = next_version(tx, active, id).await?;
    let row = row_of(active, id, version_of(next)?);
    let sealed = SealedVersion::new(active, &row, binding, value)?;
    if !count_in(tx, active, 1, 0).await? {
        return Ok(None);
    }
    sealed
        .insert(tx, active, &row, next, binding, id.by)
        .await?;
    Ok(Some(next))
}

/// Replaces a secret's value, and its binding when that differs, and deletes every other version, one that waits
/// included. `None`: the organization's key was replaced meanwhile, as for [`insert_secret`]. Otherwise the new version.
///
/// # Errors
/// [`SecretError::NotFound`], [`SecretError::EmptyValue`], [`SecretError::TooLarge`], or the database.
pub async fn rotate_secret(
    tx: &mut TenantTx,
    active: &ActiveKey,
    id: SecretId,
    binding: &Binding,
    value: &SecretValue,
) -> Result<Option<u64>, SecretError> {
    let next = next_version(tx, active, id).await?;
    let row = row_of(active, id, version_of(next)?);
    let sealed = SealedVersion::new(active, &row, binding, value)?;
    // The key's row before any version's row: a rewrap takes them in this order.
    if !count_in(tx, active, 1, 0).await? {
        return Ok(None);
    }
    sealed
        .insert(tx, active, &row, next, binding, id.by)
        .await?;
    sqlx::query(
        "UPDATE secrets SET current_version = $4, secret_kind = $5, host = $6, rotated_at = now(), \
         updated_at = now(), version = version + 1 \
         WHERE org_id = $1 AND workspace_id = $2 AND object_id = $3",
    )
    .bind(row.organization)
    .bind(row.workspace)
    .bind(row.secret)
    .bind(next)
    .bind(binding.kind())
    .bind(binding.host())
    .execute(&mut **tx)
    .await?;
    sqlx::query(
        "DELETE FROM secret_versions WHERE org_id = $1 AND workspace_id = $2 AND secret_id = $3 AND version < $4",
    )
    .bind(row.organization)
    .bind(row.workspace)
    .bind(row.secret)
    .bind(next)
    .execute(&mut **tx)
    .await?;
    Ok(Some(row.version))
}

/// A version's row as the read joins it.
#[derive(sqlx::FromRow)]
struct Stored {
    version: i64,
    kind: String,
    host: Option<String>,
    org_key_version: i32,
    dk_nonce: Vec<u8>,
    dk: Vec<u8>,
    value_nonce: Vec<u8>,
    ct: Vec<u8>,
    root_key_ref: String,
    wrapped: Option<Vec<u8>>,
}

impl<R: RootKey> Secrets<R> {
    /// The current value of a secret, for a service that uses it as `expected`. Whether the caller may use the
    /// secret is for the caller to check.
    ///
    /// # Errors
    /// [`SecretError::NotFound`]; [`SecretError::KindMismatch`] and [`SecretError::HostMismatch`], before any
    /// key is touched; [`SecretError::Unreadable`]; the root's failures; the database.
    pub async fn resolve(
        &self,
        organization: Uuid,
        workspace: Uuid,
        secret: Uuid,
        expected: &Binding,
    ) -> Result<SecretValue, SecretError> {
        let mut tx = self.store.workspace(organization, workspace).await?;
        // One statement: read apart, a rewrap and the old key's end could fall between the version and its key.
        let stored: Option<Stored> = sqlx::query_as(
            "SELECT v.version, v.kind, v.host, v.org_key_version, v.dk_nonce, v.dk, v.value_nonce, v.ct, \
             k.root_key_ref, k.wrapped \
             FROM secrets s JOIN secret_versions v ON v.org_id = s.org_id AND v.workspace_id = s.workspace_id \
             AND v.secret_id = s.object_id AND v.version = s.current_version \
             JOIN org_keys k ON k.org_id = v.org_id AND k.version = v.org_key_version \
             WHERE s.org_id = $1 AND s.workspace_id = $2 AND s.object_id = $3",
        )
        .bind(organization)
        .bind(workspace)
        .bind(secret)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(stored) = stored else {
            // One statement again: a secret made since the first one has its version.
            let lost: Option<i64> = sqlx::query_scalar(
                "SELECT s.current_version FROM secrets s \
                 WHERE s.org_id = $1 AND s.workspace_id = $2 AND s.object_id = $3 \
                 AND NOT EXISTS (SELECT 1 FROM secret_versions v WHERE v.org_id = s.org_id \
                 AND v.workspace_id = s.workspace_id AND v.secret_id = s.object_id AND v.version = s.current_version)",
            )
            .bind(organization)
            .bind(workspace)
            .bind(secret)
            .fetch_optional(&mut *tx)
            .await?;
            tx.commit().await?;
            let Some(version) = lost else {
                return Err(SecretError::NotFound(secret));
            };
            let row = SecretRow {
                organization,
                workspace,
                secret,
                version: version_of(version)?,
            };
            return Err(unreadable(&row, Level::Value));
        };
        tx.commit().await?;
        self.opened(organization, workspace, secret, stored, expected)
            .await
    }

    /// One version of a secret, for work that was asked for while it was the current one, or that tries one that waits
    /// ([`insert_waiting_version`]). A new value removes the other versions, so such work never gets another value than
    /// the one it was allowed for.
    ///
    /// # Errors
    /// [`SecretError::NotFound`] when the secret or this version of it is gone; the others as
    /// [`Secrets::resolve`].
    pub async fn resolve_version(
        &self,
        organization: Uuid,
        workspace: Uuid,
        secret: Uuid,
        version: i64,
        expected: &Binding,
    ) -> Result<SecretValue, SecretError> {
        let mut tx = self.store.workspace(organization, workspace).await?;
        let stored: Option<Stored> = sqlx::query_as(
            "SELECT v.version, v.kind, v.host, v.org_key_version, v.dk_nonce, v.dk, v.value_nonce, v.ct, \
             k.root_key_ref, k.wrapped \
             FROM secrets s JOIN secret_versions v ON v.org_id = s.org_id AND v.workspace_id = s.workspace_id \
             AND v.secret_id = s.object_id \
             JOIN org_keys k ON k.org_id = v.org_id AND k.version = v.org_key_version \
             WHERE s.org_id = $1 AND s.workspace_id = $2 AND s.object_id = $3 AND v.version = $4",
        )
        .bind(organization)
        .bind(workspace)
        .bind(secret)
        .bind(version)
        .fetch_optional(&mut *tx)
        .await?;
        tx.commit().await?;
        let stored = stored.ok_or(SecretError::NotFound(secret))?;
        self.opened(organization, workspace, secret, stored, expected)
            .await
    }

    /// The value of a stored version, once its kind and host are the expected ones.
    async fn opened(
        &self,
        organization: Uuid,
        workspace: Uuid,
        secret: Uuid,
        stored: Stored,
        expected: &Binding,
    ) -> Result<SecretValue, SecretError> {
        if stored.kind != expected.kind() {
            return Err(SecretError::KindMismatch(secret));
        }
        if stored.host.as_deref() != expected.host() {
            return Err(SecretError::HostMismatch(secret));
        }
        let row = SecretRow {
            organization,
            workspace,
            secret,
            version: version_of(stored.version)?,
        };
        let key = self
            .open_key(
                organization,
                stored.org_key_version,
                &stored.root_key_ref,
                stored.wrapped,
            )
            .await?;
        let wrapped = wrapped_of(&stored.dk_nonce, &stored.dk)?;
        let data_key =
            envelope::unwrap_data_key(&key, &aad::data_key(&row, stored.org_key_version), &wrapped)
                .ok_or_else(|| unreadable(&row, Level::DataKey))?;
        let nonce: [u8; NONCE_LEN] = stored
            .value_nonce
            .try_into()
            .map_err(|_| SecretError::BadRow("value nonce"))?;
        let bound = aad::value(&row, &stored.kind, stored.host.as_deref());
        envelope::decrypt(&data_key, &nonce, &bound, stored.ct)
            .map(SecretValue::from_zeroizing)
            .ok_or_else(|| unreadable(&row, Level::Value))
    }
}

/// A value encrypted under its own data key, and that key wrapped.
struct SealedVersion {
    data_key: WrappedDataKey,
    value: envelope::Encrypted,
}

impl SealedVersion {
    fn new(
        active: &ActiveKey,
        row: &SecretRow,
        binding: &Binding,
        value: &SecretValue,
    ) -> Result<Self, SecretError> {
        check_len(value)?;
        let data_key = envelope::random_key()?;
        let bound = aad::value(row, binding.kind(), binding.host());
        Ok(Self {
            value: envelope::encrypt(&data_key, &bound, value.expose())?,
            data_key: envelope::wrap_data_key(
                &active.key,
                &aad::data_key(row, active.version),
                &data_key,
            )?,
        })
    }

    async fn insert(
        self,
        conn: &mut PgConnection,
        active: &ActiveKey,
        row: &SecretRow,
        version: i64,
        binding: &Binding,
        by: Uuid,
    ) -> Result<(), SecretError> {
        sqlx::query(
            "INSERT INTO secret_versions (org_id, workspace_id, secret_id, version, kind, host, org_key_version, \
             dk_nonce, dk, value_nonce, ct, created_by) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12)",
        )
        .bind(row.organization)
        .bind(row.workspace)
        .bind(row.secret)
        .bind(version)
        .bind(binding.kind())
        .bind(binding.host())
        .bind(active.version)
        .bind(self.data_key.nonce.as_slice())
        .bind(self.data_key.key.as_slice())
        .bind(self.value.nonce.as_slice())
        .bind(self.value.ct)
        .bind(by)
        .execute(conn)
        .await?;
        Ok(())
    }
}

/// Refuses an empty value and one over the cap.
pub(crate) fn check_len(value: &SecretValue) -> Result<(), SecretError> {
    match value.expose().len() {
        0 => Err(SecretError::EmptyValue),
        len if len > MAX_VALUE_LEN => Err(SecretError::TooLarge { len }),
        _ => Ok(()),
    }
}

/// The stored parts of a wrapped data key.
pub(crate) fn wrapped_of(nonce: &[u8], key: &[u8]) -> Result<WrappedDataKey, SecretError> {
    let nonce: [u8; NONCE_LEN] = nonce
        .try_into()
        .map_err(|_| SecretError::BadRow("data key nonce"))?;
    let key: [u8; WRAPPED_KEY_LEN] = key
        .try_into()
        .map_err(|_| SecretError::BadRow("data key"))?;
    Ok(WrappedDataKey { nonce, key })
}

/// A stored version number, which the schema keeps at 1 or more.
pub(crate) fn version_of(stored: i64) -> Result<u64, SecretError> {
    u64::try_from(stored).map_err(|_| SecretError::BadRow("secret version"))
}

fn row_of(active: &ActiveKey, id: SecretId, version: u64) -> SecretRow {
    SecretRow {
        organization: active.organization,
        workspace: id.workspace,
        secret: id.secret,
        version,
    }
}

/// The failure of a tag, logged by its ids and level: it means a wrong key, an edited row or a bug.
pub(crate) fn unreadable(row: &SecretRow, level: Level) -> SecretError {
    let cause = Cause::new("organization ")
        .plain(&row.organization.to_string())
        .words(", workspace ")
        .plain(&row.workspace.to_string())
        .words(", secret ")
        .plain(&row.secret.to_string())
        .words(", version ")
        .plain(&row.version.to_string())
        .words(", at the ")
        .words(level.name());
    tracing::error!(cause = %cause, "KRISHIV_SECRET_UNREADABLE: a secret did not open");
    SecretError::Unreadable {
        subject: row.secret,
        version: row.version,
        level,
    }
}
