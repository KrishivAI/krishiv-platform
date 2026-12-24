// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The housekeeping of a rotation: data keys move to the organization's active key, organization keys to the
//! current root. No value is opened, and the role that runs it cannot read one.
//!
//! The rows are read with no holder set and written with the holder's two settings. A missing setting or a wrong
//! policy then changes fewer rows than were read and fails; it never commits an empty batch that looks finished.

use krishiv_platform_ext::{RootKey, RootKeyError, RootKeyRef, Wrapped};
use krishiv_platform_types::log::Cause;
use uuid::Uuid;

use crate::aad::{self, SecretRow};
use crate::envelope;
use crate::error::SecretError;
use crate::keys::{ActiveKey, Secrets, TRIES, count_in, hold, root_error};
use crate::store::{version_of, wrapped_of};

/// A data key to move: the secret, its version, the nonce and the wrapped key.
type Candidate = (Uuid, i64, Vec<u8>, Vec<u8>);

/// The new wraps, one column each, as the update takes them.
#[derive(Default)]
struct Rewrapped {
    secrets: Vec<Uuid>,
    versions: Vec<i64>,
    nonces: Vec<Vec<u8>>,
    keys: Vec<Vec<u8>>,
}

/// What one [`Secrets::rewrap_batch`] did.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Batch {
    /// The data keys moved.
    pub moved: usize,
    /// The secret versions whose data key does not open under the old organization key: they stay where they are.
    pub unreadable: Vec<(Uuid, i64)>,
    /// The last secret version read, where the next batch starts after. `None`: nothing was left to read.
    pub last: Option<(Uuid, i64)>,
}

/// What [`Secrets::rewrap_organization_keys`] did.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct RootMoves {
    /// The organization keys the current root wraps now.
    pub moved: usize,
    /// The versions whose key their root did not open: they stay under it.
    pub unreadable: Vec<i32>,
}

impl<R: RootKey> Secrets<R> {
    /// The active organization keys made more than `days` ago, as organization and version.
    ///
    /// # Errors
    /// The database.
    pub async fn keys_past(&self, days: i32) -> Result<Vec<(Uuid, i32)>, SecretError> {
        let mut tx = self.store.cross_organization().await?;
        let found = sqlx::query_as(
            "SELECT org_id, version FROM org_keys \
             WHERE state = 'active' AND created_at < now() - make_interval(days => $1) ORDER BY org_id",
        )
        .bind(days)
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(found)
    }

    /// The replaced organization keys that are not retired, as organization and version, oldest version first. One
    /// that ever sealed a value stays among them.
    ///
    /// # Errors
    /// The database.
    pub async fn retiring_keys(&self) -> Result<Vec<(Uuid, i32)>, SecretError> {
        let mut tx = self.store.cross_organization().await?;
        let found = sqlx::query_as(
            "SELECT org_id, version FROM org_keys WHERE state = 'retiring' ORDER BY org_id, version",
        )
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(found)
    }

    /// The workspaces with a secret version still under the organization key `version`.
    ///
    /// # Errors
    /// The database.
    pub async fn workspaces_under(
        &self,
        organization: Uuid,
        version: i32,
    ) -> Result<Vec<Uuid>, SecretError> {
        let mut tx = self.store.cross_organization().await?;
        let found = sqlx::query_scalar(
            "SELECT DISTINCT workspace_id FROM secret_versions WHERE org_id = $1 AND org_key_version = $2 \
             ORDER BY workspace_id",
        )
        .bind(organization)
        .bind(version)
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(found)
    }

    /// Reads up to `limit` data keys of one workspace under the organization key `from`, in order from the one after
    /// `after`, and moves them to the active key. One that does not open is passed over and reported, so it holds
    /// up no other. Call it with the `last` of the batch before until that is `None`; it is `None` at once when
    /// `from` is the active key.
    ///
    /// # Errors
    /// [`SecretError::RewrapMismatch`] when a row went away meanwhile: nothing is written, and the next pass reads
    /// again. The same workspace failing twice in a row is an alert. Otherwise as [`Secrets::ensure_active`].
    pub async fn rewrap_batch(
        &self,
        organization: Uuid,
        workspace: Uuid,
        from: i32,
        after: Option<(Uuid, i64)>,
        limit: u16,
    ) -> Result<Batch, SecretError> {
        for _ in 0..TRIES {
            let active = self.ensure_active(organization).await?;
            if active.version == from {
                return Ok(Batch::default());
            }
            let rows = self
                .candidates(organization, workspace, from, after, limit)
                .await?;
            let Some((secret, version, ..)) = rows.last() else {
                return Ok(Batch::default());
            };
            let last = Some((*secret, *version));
            let old = ActiveKey {
                organization,
                version: from,
                key: self.load_key(organization, from).await?,
            };
            let (new, unreadable) = rewrap(&old, &active, workspace, &rows)?;
            let moved = new.secrets.len();
            if moved == 0 || self.write_batch(&active, workspace, from, &new).await? {
                return Ok(Batch {
                    moved,
                    unreadable,
                    last,
                });
            }
        }
        Err(SecretError::KeyContention(organization))
    }

    async fn candidates(
        &self,
        organization: Uuid,
        workspace: Uuid,
        from: i32,
        after: Option<(Uuid, i64)>,
        limit: u16,
    ) -> Result<Vec<Candidate>, SecretError> {
        let mut tx = self.store.cross_organization().await?;
        let rows = sqlx::query_as(
            "SELECT secret_id, version, dk_nonce, dk FROM secret_versions \
             WHERE org_id = $1 AND workspace_id = $2 AND org_key_version = $3 \
             AND ($5::uuid IS NULL OR (secret_id, version) > ($5, $6::bigint)) \
             ORDER BY secret_id, version LIMIT $4",
        )
        .bind(organization)
        .bind(workspace)
        .bind(from)
        .bind(i64::from(limit))
        .bind(after.map(|(secret, _)| secret))
        .bind(after.map(|(_, version)| version))
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(rows)
    }

    /// `false` when `active` was replaced before the count: the wraps are dropped.
    async fn write_batch(
        &self,
        active: &ActiveKey,
        workspace: Uuid,
        from: i32,
        new: &Rewrapped,
    ) -> Result<bool, SecretError> {
        let organization = active.organization;
        let read = new.secrets.len();
        let wraps = i64::try_from(read).map_err(|_| SecretError::BadRow("rewrap batch"))?;
        let mut tx = self.store.cross_organization().await?;
        hold(&mut tx, Some(organization), Some(workspace)).await?;
        if !count_in(&mut tx, active, wraps, 0).await? {
            return Ok(false);
        }
        let changed = sqlx::query(
            "UPDATE secret_versions v SET org_key_version = $4, dk_nonce = n.dk_nonce, dk = n.dk \
             FROM unnest($5::uuid[], $6::bigint[], $7::bytea[], $8::bytea[]) AS n (secret_id, version, dk_nonce, dk) \
             WHERE v.org_id = $1 AND v.workspace_id = $2 AND v.org_key_version = $3 \
             AND v.secret_id = n.secret_id AND v.version = n.version",
        )
        .bind(organization)
        .bind(workspace)
        .bind(from)
        .bind(active.version)
        .bind(&new.secrets)
        .bind(&new.versions)
        .bind(&new.nonces)
        .bind(&new.keys)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        if usize::try_from(changed) != Ok(read) {
            // Dropping the transaction takes the count back too.
            let cause = Cause::new("organization ")
                .plain(&organization.to_string())
                .words(", workspace ")
                .plain(&workspace.to_string())
                .words(", key version ")
                .plain(&from.to_string())
                .words(" to ")
                .plain(&active.version.to_string())
                .words(": read ")
                .number(read)
                .words(", changed ")
                .plain(&changed.to_string());
            tracing::warn!(cause = %cause, "a rewrap batch changed another number of rows than it read");
            return Err(SecretError::RewrapMismatch {
                organization,
                read,
                changed,
            });
        }
        tx.commit().await?;
        Ok(true)
    }

    /// The organizations with a key still wrapped by `root`. None: its file can go, after
    /// [`Secrets::forget_root`].
    ///
    /// # Errors
    /// The database.
    pub async fn organizations_under(&self, root: &RootKeyRef) -> Result<Vec<Uuid>, SecretError> {
        let mut tx = self.store.cross_organization().await?;
        let found = sqlx::query_scalar(
            "SELECT DISTINCT org_id FROM org_keys WHERE root_key_ref = $1 AND wrapped IS NOT NULL ORDER BY org_id",
        )
        .bind(root.as_str())
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(found)
    }

    /// Wraps the organization's keys that another root wrapped by its current one. The keys stay the same, so no
    /// data key and no count changes. A key its root does not open is passed over and reported: the others move.
    ///
    /// # Errors
    /// The root or the database; keys already moved stay moved.
    pub async fn rewrap_organization_keys(
        &self,
        organization: Uuid,
    ) -> Result<RootMoves, SecretError> {
        let current = self.root.current(organization);
        let mut tx = self.store.cross_organization().await?;
        let rows: Vec<(i32, String, Vec<u8>)> = sqlx::query_as(
            "SELECT version, root_key_ref, wrapped FROM org_keys \
             WHERE org_id = $1 AND root_key_ref <> $2 AND wrapped IS NOT NULL ORDER BY version",
        )
        .bind(organization)
        .bind(current.as_str())
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        let mut done = RootMoves::default();
        for (version, old_ref, wrapped) in rows {
            let old = RootKeyRef::parse(&old_ref).ok_or(SecretError::BadRow("root key ref"))?;
            // Not from memory: what is written next must come from the bytes it replaces.
            let bound = aad::org_key(self.install, organization, version, &old_ref);
            let key = match self.root.unwrap(&old, &bound, &Wrapped::new(wrapped)).await {
                Ok(key) => key,
                Err(RootKeyError::NotOpened { .. }) => {
                    done.unreadable.push(version);
                    continue;
                }
                Err(e) => return Err(root_error(organization, version, &e)),
            };
            let bound = aad::org_key(self.install, organization, version, current.as_str());
            let wrapped = self
                .root
                .wrap(&current, &bound, &key)
                .await
                .map_err(|e| root_error(organization, version, &e))?;
            let mut tx = self.store.cross_organization().await?;
            hold(&mut tx, Some(organization), None).await?;
            // A version retired meanwhile has no key any more and must not get one back.
            let changed = sqlx::query(
                "UPDATE org_keys SET root_key_ref = $4, wrapped = $5 \
                 WHERE org_id = $1 AND version = $2 AND root_key_ref = $3 AND wrapped IS NOT NULL",
            )
            .bind(organization)
            .bind(version)
            .bind(&old_ref)
            .bind(current.as_str())
            .bind(wrapped.as_bytes())
            .execute(&mut *tx)
            .await?
            .rows_affected();
            tx.commit().await?;
            done.moved += usize::from(changed == 1);
        }
        Ok(done)
    }

    /// Drops the start check of a root that wraps no organization key any more. `false` while one is left, or
    /// when it had no check.
    ///
    /// Only for a root that is no longer the current one of any replica: its check is what a replica started with
    /// the wrong file fails on. The caller passes the refs of the old files, never the current one.
    ///
    /// # Errors
    /// The database.
    pub async fn forget_root(&self, root: &RootKeyRef) -> Result<bool, SecretError> {
        let mut tx = self.store.cross_organization().await?;
        let dropped = sqlx::query(
            "DELETE FROM root_key_checks WHERE root_key_ref = $1 \
             AND NOT EXISTS (SELECT 1 FROM org_keys WHERE root_key_ref = $1 AND wrapped IS NOT NULL)",
        )
        .bind(root.as_str())
        .execute(&mut *tx)
        .await?
        .rows_affected();
        tx.commit().await?;
        Ok(dropped == 1)
    }
}

/// The new wraps of `rows`, and the rows whose data key does not open.
fn rewrap(
    old: &ActiveKey,
    active: &ActiveKey,
    workspace: Uuid,
    rows: &[Candidate],
) -> Result<(Rewrapped, Vec<(Uuid, i64)>), SecretError> {
    let mut new = Rewrapped::default();
    let mut unreadable = Vec::new();
    for (secret, version, nonce, key) in rows {
        let row = SecretRow {
            organization: active.organization,
            workspace,
            secret: *secret,
            version: version_of(*version)?,
        };
        let opened = wrapped_of(nonce, key).ok().and_then(|stored| {
            envelope::unwrap_data_key(&old.key, &aad::data_key(&row, old.version), &stored)
        });
        let Some(data_key) = opened else {
            unreadable.push((*secret, *version));
            continue;
        };
        let bound = aad::data_key(&row, active.version);
        let wrapped = envelope::wrap_data_key(&active.key, &bound, &data_key)?;
        new.secrets.push(*secret);
        new.versions.push(*version);
        new.nonces.push(wrapped.nonce.to_vec());
        new.keys.push(wrapped.key.to_vec());
    }
    Ok((new, unreadable))
}
