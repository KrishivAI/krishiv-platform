// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Organization keys: made on first use, wrapped by the root, counted, rotated and retired.
//!
//! No call to the root is made while a database connection is held: a key service that hangs must not drain the
//! pool. A write therefore takes its [`ActiveKey`] first ([`Secrets::ensure_active`]) and proves inside its own
//! transaction that the key is still the active one, by counting under it ([`count_in`]).

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use krishiv_platform_ext::{Key32, RootKey, RootKeyError, RootKeyRef, Wrapped};
use krishiv_platform_store::{CrossOrgTx, Store, StoreError};
use krishiv_platform_types::log::Cause;
use sqlx::PgConnection;
use uuid::Uuid;

use crate::aad;
use crate::envelope;
use crate::error::{Level, SecretError, root_cause};

/// How long an opened organization key is served from memory: a switched-off root stops new reads within it.
const CACHE_TTL: Duration = Duration::from_secs(5 * 60);
/// The wraps after which an organization key is replaced: a quarter of the 2^32 limit of random 96-bit nonces.
const WRAP_CEILING: i64 = 1 << 30;
/// How often a write starts again when the active key changes under it.
pub(crate) const TRIES: usize = 4;

/// The secrets' store: the root, the database and the organization keys opened lately.
#[expect(missing_debug_implementations, reason = "it holds opened keys")]
pub struct Secrets<R> {
    pub(crate) root: R,
    pub(crate) install: Uuid,
    pub(crate) store: Store,
    opened: Mutex<HashMap<(Uuid, i32), Opened>>,
    ttl: Duration,
}

struct Opened {
    key: Arc<Key32>,
    at: Instant,
}

/// An organization's active key, opened.
#[expect(missing_debug_implementations, reason = "it holds a key")]
pub struct ActiveKey {
    pub(crate) organization: Uuid,
    pub(crate) version: i32,
    pub(crate) key: Arc<Key32>,
}

struct KeyRow {
    version: i32,
    root_key_ref: String,
    wrapped: Option<Vec<u8>>,
    wraps: i64,
}

type KeyColumns = (i32, String, Option<Vec<u8>>, i64);

impl From<KeyColumns> for KeyRow {
    fn from((version, root_key_ref, wrapped, wraps): KeyColumns) -> Self {
        Self {
            version,
            root_key_ref,
            wrapped,
            wraps,
        }
    }
}

impl<R: RootKey> Secrets<R> {
    /// The store of the install `install`, whose id is bound into every organization key.
    pub fn new(root: R, install: Uuid, store: Store) -> Self {
        Self {
            root,
            install,
            store,
            opened: Mutex::new(HashMap::new()),
            ttl: CACHE_TTL,
        }
    }

    /// Serves opened keys for `ttl` instead of five minutes (tests).
    #[must_use]
    pub fn with_cache_ttl(mut self, ttl: Duration) -> Self {
        self.ttl = ttl;
        self
    }

    /// The organization's active key, made on first use and replaced at the wrap ceiling. Call it before opening
    /// the transaction that writes. The ceiling is read before the write counts, so writes in flight may pass it by
    /// as many wraps as they make.
    ///
    /// # Errors
    /// The root ([`SecretError::KeyRefused`], [`SecretError::KeyUnavailable`], [`SecretError::Unreadable`]),
    /// [`SecretError::KeyContention`], or the database.
    pub async fn ensure_active(&self, organization: Uuid) -> Result<ActiveKey, SecretError> {
        for _ in 0..TRIES {
            let Some(row) = self.active_row(organization).await? else {
                self.make_first(organization).await?;
                continue;
            };
            if row.wraps >= WRAP_CEILING {
                self.rotate_from(organization, row.version).await?;
                continue;
            }
            let version = row.version;
            let key = self
                .open_key(organization, version, &row.root_key_ref, row.wrapped)
                .await?;
            return Ok(ActiveKey {
                organization,
                version,
                key,
            });
        }
        Err(SecretError::KeyContention(organization))
    }

    /// The version of the active key, `None` before the first one. Makes nothing.
    pub(crate) async fn active_version(
        &self,
        organization: Uuid,
    ) -> Result<Option<i32>, SecretError> {
        Ok(self.active_row(organization).await?.map(|row| row.version))
    }

    async fn active_row(&self, organization: Uuid) -> Result<Option<KeyRow>, SecretError> {
        let mut tx = self.store.organization(organization).await?;
        let row: Option<KeyColumns> = sqlx::query_as(
            "SELECT version, root_key_ref, wrapped, wraps FROM org_keys WHERE org_id = $1 AND state = 'active'",
        )
        .bind(organization)
        .fetch_optional(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(row.map(KeyRow::from))
    }

    /// Makes version 1. Of two first writes one inserts; both then read the same row.
    async fn make_first(&self, organization: Uuid) -> Result<(), SecretError> {
        let (key_ref, wrapped) = self.wrap_new(organization, 1).await?;
        let mut tx = self.store.organization(organization).await?;
        sqlx::query(
            "INSERT INTO org_keys (org_id, version, state, root_key_ref, wrapped) VALUES ($1, 1, 'active', $2, $3) \
             ON CONFLICT DO NOTHING",
        )
        .bind(organization)
        .bind(key_ref.as_str())
        .bind(wrapped.as_bytes())
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    async fn wrap_new(
        &self,
        organization: Uuid,
        version: i32,
    ) -> Result<(RootKeyRef, Wrapped), SecretError> {
        let key_ref = self.root.current(organization);
        let key = envelope::random_key()?;
        let bound = aad::org_key(self.install, organization, version, key_ref.as_str());
        let wrapped = self
            .root
            .wrap(&key_ref, &bound, &key)
            .await
            .map_err(|e| root_error(organization, version, &e))?;
        Ok((key_ref, wrapped))
    }

    /// Replaces the active version `version` by the next one. `false` when it was no longer active: another
    /// rotation won, and the caller goes on with that one's key.
    ///
    /// # Errors
    /// The root or the database; the old version then stays active.
    pub async fn rotate_from(&self, organization: Uuid, version: i32) -> Result<bool, SecretError> {
        let next = version
            .checked_add(1)
            .ok_or(SecretError::BadRow("organization key version"))?;
        // Before the transaction: the wrap is lost when another rotation wins, and no lock waits for the root.
        let (key_ref, wrapped) = self.wrap_new(organization, next).await?;
        let mut tx = self.store.cross_organization().await?;
        hold(&mut tx, Some(organization), None).await?;
        // The old row leaves `active` first: the unique index never sees two.
        let left = sqlx::query(
            "UPDATE org_keys SET state = 'retiring', retiring_at = now() \
             WHERE org_id = $1 AND version = $2 AND state = 'active'",
        )
        .bind(organization)
        .bind(version)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        if left == 0 {
            return Ok(false);
        }
        sqlx::query(
            "INSERT INTO org_keys (org_id, version, state, root_key_ref, wrapped) VALUES ($1, $2, 'active', $3, $4)",
        )
        .bind(organization)
        .bind(next)
        .bind(key_ref.as_str())
        .bind(wrapped.as_bytes())
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(true)
    }

    /// The organization key `version`, active or retiring, from memory or opened by the root.
    pub(crate) async fn load_key(
        &self,
        organization: Uuid,
        version: i32,
    ) -> Result<Arc<Key32>, SecretError> {
        if let Some(key) = self.cached(organization, version) {
            return Ok(key);
        }
        let mut tx = self.store.organization(organization).await?;
        let row: Option<KeyColumns> = sqlx::query_as(
            "SELECT version, root_key_ref, wrapped, wraps FROM org_keys WHERE org_id = $1 AND version = $2",
        )
        .bind(organization)
        .bind(version)
        .fetch_optional(&mut *tx)
        .await?;
        tx.commit().await?;
        let row = row.ok_or_else(|| unreadable(organization, version))?;
        let row = KeyRow::from(row);
        self.open_key(organization, version, &row.root_key_ref, row.wrapped)
            .await
    }

    /// The key of a row a caller read: from memory, or opened by the root.
    pub(crate) async fn open_key(
        &self,
        organization: Uuid,
        version: i32,
        root_key_ref: &str,
        wrapped: Option<Vec<u8>>,
    ) -> Result<Arc<Key32>, SecretError> {
        if let Some(key) = self.cached(organization, version) {
            return Ok(key);
        }
        // A retired version keeps no key.
        let wrapped = wrapped.ok_or_else(|| unreadable(organization, version))?;
        let key_ref = RootKeyRef::parse(root_key_ref).ok_or(SecretError::BadRow("root key ref"))?;
        let bound = aad::org_key(self.install, organization, version, key_ref.as_str());
        let key = self
            .root
            .unwrap(&key_ref, &bound, &Wrapped::new(wrapped))
            .await
            .map_err(|e| root_error(organization, version, &e))?;
        let key = Arc::new(key);
        let mut opened = self.opened.lock().unwrap_or_else(PoisonError::into_inner);
        opened.retain(|_, o| o.at.elapsed() < self.ttl);
        opened.insert(
            (organization, version),
            Opened {
                key: Arc::clone(&key),
                at: Instant::now(),
            },
        );
        Ok(key)
    }

    fn cached(&self, organization: Uuid, version: i32) -> Option<Arc<Key32>> {
        let opened = self.opened.lock().unwrap_or_else(PoisonError::into_inner);
        opened
            .get(&(organization, version))
            .filter(|o| o.at.elapsed() < self.ttl)
            .map(|o| Arc::clone(&o.key))
    }

    /// Retires a `retiring` version nothing names any more, and drops its key. `false` when a secret still names
    /// it, when anything was ever sealed under it, or when it is not `retiring`.
    ///
    /// # Errors
    /// The database.
    pub async fn retire_key(&self, organization: Uuid, version: i32) -> Result<bool, SecretError> {
        let mut tx = self.store.cross_organization().await?;
        hold(&mut tx, Some(organization), None).await?;
        // A write that counted under this version holds the lock until its row is committed.
        let seals: Option<i64> = sqlx::query_scalar(
            "SELECT seals FROM org_keys WHERE org_id = $1 AND version = $2 AND state = 'retiring' FOR UPDATE",
        )
        .bind(organization)
        .bind(version)
        .fetch_optional(&mut *tx)
        .await?;
        if seals != Some(0) {
            return Ok(false);
        }
        // With no holder the role reads every workspace; under the organization alone it would see no row.
        hold(&mut tx, None, None).await?;
        let used: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM secret_versions WHERE org_id = $1 AND org_key_version = $2)",
        )
        .bind(organization)
        .bind(version)
        .fetch_one(&mut *tx)
        .await?;
        if used {
            return Ok(false);
        }
        hold(&mut tx, Some(organization), None).await?;
        let retired = sqlx::query(
            "UPDATE org_keys SET state = 'retired', wrapped = NULL, retired_at = now() \
             WHERE org_id = $1 AND version = $2 AND state = 'retiring'",
        )
        .bind(organization)
        .bind(version)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        tx.commit().await?;
        Ok(retired == 1)
    }
}

/// Counts `wraps` (and `seals`) under `active` in the caller's transaction, right before the rows are written.
/// `false`: the key is no longer the active one. The caller drops what it wrapped and starts again. The key's
/// row stays locked until the transaction ends, so a rotation waits for the write.
pub(crate) async fn count_in(
    conn: &mut PgConnection,
    active: &ActiveKey,
    wraps: i64,
    seals: i64,
) -> Result<bool, SecretError> {
    let counted = sqlx::query(
        "UPDATE org_keys SET wraps = wraps + $3, seals = seals + $4 \
         WHERE org_id = $1 AND version = $2 AND state = 'active'",
    )
    .bind(active.organization)
    .bind(active.version)
    .bind(wraps)
    .bind(seals)
    .execute(conn)
    .await?;
    Ok(counted.rows_affected() == 1)
}

/// Sets whose rows the cross-organization transaction acts on; `None` clears the setting.
pub(crate) async fn hold(
    tx: &mut CrossOrgTx,
    organization: Option<Uuid>,
    workspace: Option<Uuid>,
) -> Result<(), StoreError> {
    let text = |id: Option<Uuid>| id.map(|i| i.to_string()).unwrap_or_default();
    sqlx::query(
        "SELECT set_config('krishiv.org_id', $1, true), set_config('krishiv.workspace_id', $2, true)",
    )
    .bind(text(organization))
    .bind(text(workspace))
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// An organization key its root did not open, or without its bytes, logged by its ids: it means a wrong root key, an
/// edited row or a bug.
pub(crate) fn unreadable(organization: Uuid, version: i32) -> SecretError {
    let cause = Cause::new("organization ")
        .plain(&organization.to_string())
        .words(", key version ")
        .plain(&version.to_string())
        .words(", at the ")
        .words(Level::OrganizationKey.name());
    tracing::error!(cause = %cause, "KRISHIV_SECRET_UNREADABLE: an organization key did not open");
    SecretError::Unreadable {
        subject: organization,
        version: u64::try_from(version).unwrap_or_default(),
        level: Level::OrganizationKey,
    }
}

/// The root's failure, as the store's. The provider's own words go to the log: they hold no key.
pub(crate) fn root_error(organization: Uuid, version: i32, error: &RootKeyError) -> SecretError {
    let failed = match error {
        RootKeyError::Unavailable { .. } => SecretError::KeyUnavailable(organization),
        RootKeyError::Refused { .. } => SecretError::KeyRefused(organization),
        // It did answer, and that has its own line.
        RootKeyError::NotOpened { .. } => return unreadable(organization, version),
    };
    let cause = Cause::new("organization ")
        .plain(&organization.to_string())
        .words(", key version ")
        .plain(&version.to_string())
        .words(": ")
        .cause(&root_cause(error));
    tracing::warn!(cause = %cause, "an organization key's root did not answer");
    failed
}
