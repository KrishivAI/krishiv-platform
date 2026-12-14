// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! Storing an uploaded bundle: the tar of a project's files, kept as bytes and never unpacked.
//!
//! An upload belongs to its uploader. Nothing here tells one person that another uploaded the same files: each has a
//! row, and is charged for all the bytes.

use std::collections::{BTreeMap, BTreeSet};

use krishiv_platform_store::{StoreError, TenantTx};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::room::{Full, Hash, Limits, Removed, Want, make_room, sweep};
use crate::stored;

/// The largest bundle.
pub const BUNDLE_BYTES: usize = 1024 * 1024;

/// The uploads of one person in one project. The next one takes the place of the oldest.
pub const UPLOADS: i64 = 50;

/// The uploads of one person in the workspace, over all project names: a name costs nothing, since the project need
/// not exist. The next one takes the place of the oldest here too.
pub const UPLOADS_IN_ALL: i64 = 500;

/// A bundle to store.
#[derive(Debug, Clone, Copy)]
pub struct Bundle<'a> {
    /// The organization.
    pub org: Uuid,
    /// The workspace.
    pub workspace: Uuid,
    /// The project's name. The project need not exist: the first plan makes it.
    pub project: &'a str,
    /// Who uploads.
    pub uploader: Uuid,
    /// The tar.
    pub tar: &'a [u8],
    /// Its hash, from [`hash`]: worked out before the workspace's lock is taken.
    pub hash: Hash,
}

/// Why a bundle was not stored. The caller drops the transaction.
#[derive(Debug, thiserror::Error)]
pub enum NotStored {
    /// A limit leaves no room that may be taken.
    #[error("no room is left at the limit of the {0:?}")]
    Full(Full),
    /// The database refused.
    #[error(transparent)]
    Store(#[from] StoreError),
}

/// The SHA-256 of a tar, which is its version.
#[must_use]
pub fn hash(tar: &[u8]) -> Hash {
    Sha256::digest(tar).into()
}

/// Stores `bundle` in `tx`, and takes what has to go for it. Answers what went: each of its `lost` needs an audit
/// record.
///
/// The same files uploaded again by the same person are stored already; their upload only becomes new, since its
/// plan is probably on the way again.
///
/// # Errors
/// [`NotStored`].
pub async fn store(
    tx: &mut TenantTx,
    bundle: Bundle<'_>,
    limits: Limits,
) -> Result<Removed, NotStored> {
    let Bundle {
        org,
        workspace,
        project,
        uploader,
        tar,
        hash,
    } = bundle;
    stored::lock(tx, org, workspace).await?;
    let mut storage = stored::read(tx).await?;
    let again = sqlx::query(
        "UPDATE project_bundles SET uploaded_at = clock_timestamp() \
         WHERE project_name = $1 AND uploaded_by = $2 AND hash = $3",
    )
    .bind(project)
    .bind(uploader)
    .bind(hash.as_slice())
    .execute(&mut **tx)
    .await
    .map_err(StoreError::from)?;
    if again.rows_affected() > 0 {
        // Who takes the lock removes loose bytes, also without pressure: plans that expired may have left some.
        let removed = sweep(&mut storage, BTreeSet::from([hash]));
        stored::write(tx, &removed).await?;
        return Ok(removed);
    }
    let instead_of = match at_limit(tx, uploader, Some(project), UPLOADS).await? {
        Some(oldest) => Some(oldest),
        None => at_limit(tx, uploader, None, UPLOADS_IN_ALL).await?,
    };
    let size = u64::try_from(tar.len()).unwrap_or(u64::MAX);
    let want = Want {
        principal: uploader,
        charge: size,
        own_limit: true,
        store: BTreeMap::from([(hash, size)]),
        names: BTreeSet::new(),
        instead_of,
    };
    let removed = make_room(&mut storage, &want, limits).map_err(NotStored::Full)?;
    stored::write(tx, &removed).await?;
    sqlx::query(
        "INSERT INTO project_blobs (org_id, workspace_id, hash, bytes, size) VALUES ($1, $2, $3, $4, $5) \
         ON CONFLICT (org_id, workspace_id, hash) DO NOTHING",
    )
    .bind(org)
    .bind(workspace)
    .bind(hash.as_slice())
    .bind(tar)
    .bind(i64::try_from(size).unwrap_or(i64::MAX))
    .execute(&mut **tx)
    .await
    .map_err(StoreError::from)?;
    sqlx::query(
        "INSERT INTO project_bundles (org_id, workspace_id, id, project_name, uploaded_by, hash, uploaded_at) \
         VALUES ($1, $2, $3, $4, $5, $6, clock_timestamp())",
    )
    .bind(org)
    .bind(workspace)
    .bind(Uuid::now_v7())
    .bind(project)
    .bind(uploader)
    .bind(hash.as_slice())
    .execute(&mut **tx)
    .await
    .map_err(StoreError::from)?;
    Ok(removed)
}

/// The oldest upload of `uploader`, in `project` or in all, if there are `limit` of them.
async fn at_limit(
    tx: &mut TenantTx,
    uploader: Uuid,
    project: Option<&str>,
    limit: i64,
) -> Result<Option<Uuid>, StoreError> {
    sqlx::query_scalar(
        "SELECT id FROM project_bundles WHERE uploaded_by = $1 AND ($2::text IS NULL OR project_name = $2) \
         ORDER BY uploaded_at DESC, id DESC OFFSET $3 LIMIT 1",
    )
    .bind(uploader)
    .bind(project)
    .bind(limit - 1)
    .fetch_optional(&mut **tx)
    .await
    .map_err(StoreError::from)
}
