// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The sync state of a Git volume and the seam of the sync itself.
//!
//! [`VolumeSync`] fetches a repository's commit into a volume; the platform starts it and does no Git itself. The
//! state here allows one sync of a volume at a time (a lease on its row) and records what the last one did.
//!
//! Who may call this is decided by the caller: nothing here checks a privilege.

use std::time::Duration;

use sqlx::{PgConnection, Row};
use uuid::Uuid;

/// How long a sync holds a volume: a sync that runs longer has lost it.
pub const SYNC_LEASE: Duration = Duration::from_secs(15 * 60);

/// A sync the lease is taken for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartedSync {
    /// The organization.
    pub org_id: Uuid,
    /// The workspace.
    pub workspace_id: Uuid,
    /// The volume.
    pub volume_id: Uuid,
    /// The principal whose right to read the secret the sync uses.
    pub sync_as: Uuid,
    /// The lease's holder: the result is recorded under it.
    pub holder: Uuid,
}

/// What runs a sync.
pub trait VolumeSync: Send + Sync {
    /// Whether syncs can run in this install. A request for one is answered 503 when not.
    fn configured(&self) -> bool;

    /// Starts `sync` and returns at once; the sync records its own result with [`succeeded`] or [`failed`].
    fn start(&self, sync: StartedSync);
}

/// An install with nothing that runs a sync.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoVolumeSync;

impl VolumeSync for NoVolumeSync {
    fn configured(&self) -> bool {
        false
    }

    fn start(&self, _sync: StartedSync) {}
}

/// What the syncs of a volume have done.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncState {
    /// The principal a timer's sync acts as.
    pub sync_as: Uuid,
    /// Whether a sync holds the volume now.
    pub running: bool,
    /// When the last sync began.
    pub last_attempt_at: Option<jiff::Timestamp>,
    /// The error class of the last sync, when it failed.
    pub last_error_code: Option<String>,
    /// When the last successful sync ended.
    pub last_synced_at: Option<jiff::Timestamp>,
    /// The commit it wrote.
    pub last_commit: Option<String>,
    /// The failures since the last success.
    pub failures: i32,
}

/// The state of `volume`; `None` when it is not a Git volume.
///
/// # Errors
/// The database failed.
pub async fn state(
    conn: &mut PgConnection,
    volume: Uuid,
) -> Result<Option<SyncState>, sqlx::Error> {
    let row = sqlx::query(
        "SELECT sync_as, coalesce(lease_until > clock_timestamp(), false) AS running, \
                (extract(epoch FROM last_attempt_at) * 1000000)::bigint AS attempt, last_error_code, \
                (extract(epoch FROM last_synced_at) * 1000000)::bigint AS synced, last_commit, failures \
         FROM volume_git_syncs WHERE volume_id = $1",
    )
    .bind(volume)
    .fetch_optional(conn)
    .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    let at = |column: &str| -> Result<Option<jiff::Timestamp>, sqlx::Error> {
        row.try_get::<Option<i64>, _>(column)?
            .map(|micros| {
                jiff::Timestamp::from_microsecond(micros).map_err(|e| sqlx::Error::Decode(e.into()))
            })
            .transpose()
    };
    Ok(Some(SyncState {
        sync_as: row.try_get("sync_as")?,
        running: row.try_get("running")?,
        last_attempt_at: at("attempt")?,
        last_error_code: row.try_get("last_error_code")?,
        last_synced_at: at("synced")?,
        last_commit: row.try_get("last_commit")?,
        failures: row.try_get("failures")?,
    }))
}

/// Takes the lease of `volume` for a new sync; `None` when a sync holds it or it is not a Git volume.
///
/// # Errors
/// The database failed.
pub async fn claim(
    conn: &mut PgConnection,
    volume: Uuid,
) -> Result<Option<StartedSync>, sqlx::Error> {
    let holder = Uuid::now_v7();
    let claimed: Option<(Uuid, Uuid, Uuid)> = sqlx::query_as(
        "UPDATE volume_git_syncs SET lease_holder = $2, \
                lease_until = clock_timestamp() + make_interval(secs => $3), \
                last_attempt_at = clock_timestamp(), updated_at = clock_timestamp(), version = version + 1 \
         WHERE volume_id = $1 AND (lease_until IS NULL OR lease_until <= clock_timestamp()) \
         RETURNING org_id, workspace_id, sync_as",
    )
    .bind(volume)
    .bind(holder)
    .bind(SYNC_LEASE.as_secs_f64())
    .fetch_optional(conn)
    .await?;
    Ok(claimed.map(|(org_id, workspace_id, sync_as)| StartedSync {
        org_id,
        workspace_id,
        volume_id: volume,
        sync_as,
        holder,
    }))
}

/// Records that the sync `holder` runs wrote `commit`, and ends its lease. `false`, and nothing recorded, when it
/// no longer holds the volume.
///
/// # Errors
/// The database failed.
pub async fn succeeded(
    conn: &mut PgConnection,
    volume: Uuid,
    holder: Uuid,
    commit: &str,
) -> Result<bool, sqlx::Error> {
    let done = sqlx::query(
        "UPDATE volume_git_syncs SET lease_holder = NULL, lease_until = NULL, last_error_code = NULL, \
                last_synced_at = clock_timestamp(), last_commit = $3, failures = 0, \
                updated_at = clock_timestamp(), version = version + 1 \
         WHERE volume_id = $1 AND lease_holder = $2 AND lease_until > clock_timestamp()",
    )
    .bind(volume)
    .bind(holder)
    .bind(commit)
    .execute(conn)
    .await?;
    Ok(done.rows_affected() == 1)
}

/// Records that the sync `holder` runs failed with the error class `code`, and ends its lease. `false`, and nothing
/// recorded, when it no longer holds the volume.
///
/// # Errors
/// The database failed.
pub async fn failed(
    conn: &mut PgConnection,
    volume: Uuid,
    holder: Uuid,
    code: &str,
) -> Result<bool, sqlx::Error> {
    let done = sqlx::query(
        "UPDATE volume_git_syncs SET lease_holder = NULL, lease_until = NULL, last_error_code = $3, \
                failures = failures + 1, updated_at = clock_timestamp(), version = version + 1 \
         WHERE volume_id = $1 AND lease_holder = $2 AND lease_until > clock_timestamp()",
    )
    .bind(volume)
    .bind(holder)
    .bind(code)
    .execute(conn)
    .await?;
    Ok(done.rows_affected() == 1)
}
