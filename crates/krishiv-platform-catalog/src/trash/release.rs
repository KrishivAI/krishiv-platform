// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The install's safety stop and its release (`storage.md` section 5.5): a purge that would delete more than
//! [`STOP_OBJECTS`] tables and volumes, or [`STOP_BYTES`], because their period ended deletes none of them until an
//! operator releases them.
//!
//! What a release allows is named by a time: the objects whose period ended at or before it. Such an object cannot be
//! undropped and no object joins them later, so what is released is at most what the operator was shown, and what falls
//! due afterwards is counted anew.

use jiff::Timestamp;
use krishiv_platform_store::StoreError;
use sqlx::PgConnection;

use super::{PURGE_MARGIN, ROWS_ONLY_KINDS, STOP_BYTES, STOP_OBJECTS};

/// The `install_settings` key of the time a release last allowed the purge through.
const RELEASED_THROUGH_KEY: &str = "catalog.purge_released_through";

/// The tables and volumes the install's safety stop holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stopped {
    /// How many tables and volumes.
    pub objects: i64,
    /// The tables' stored bytes; a volume counts none.
    pub bytes: i64,
}

/// The time the last release allowed the purge through; `None` before one.
///
/// # Errors
/// The store, or a value that is not a time.
pub async fn released_through(conn: &mut PgConnection) -> Result<Option<Timestamp>, StoreError> {
    let value: Option<String> =
        sqlx::query_scalar("SELECT value FROM install_settings WHERE key = $1")
            .bind(RELEASED_THROUGH_KEY)
            .fetch_optional(conn)
            .await?;
    value
        .map(|v| {
            v.parse()
                .map_err(|e| StoreError::Schema(format!("{RELEASED_THROUGH_KEY} `{v}`: {e}")))
        })
        .transpose()
}

/// What the safety stop holds of the objects with files whose period ended at or before `due` and that no release
/// allows; `None` when they are under its limits. Requested purges have a stop per workspace
/// ([`held_purges`](super::held_purges)). Run it as the cross-organization role, for the whole install.
///
/// # Errors
/// The store.
pub async fn stopped(
    conn: &mut PgConnection,
    due: Timestamp,
) -> Result<Option<Stopped>, StoreError> {
    let released = released_through(&mut *conn).await?;
    let (objects, bytes): (i64, i64) = sqlx::query_as(concat!(
        "SELECT count(*), coalesce(sum(t.stored_bytes), 0)::bigint FROM objects o LEFT JOIN tables t \
           ON t.org_id = o.org_id AND t.workspace_id = o.workspace_id AND t.object_id = o.id \
         WHERE o.deleted_at IS NOT NULL AND o.purge_after <= ",
        at!(),
        " AND ($3::bigint IS NULL OR o.purge_after > timestamptz 'epoch' + $3::bigint * interval '1 microsecond') \
         AND o.purge_requested_at IS NULL AND NOT o.kind = ANY($2)"
    ))
    .bind(due.as_microsecond())
    .bind(&ROWS_ONLY_KINDS[..])
    .bind(released.map(Timestamp::as_microsecond))
    .fetch_one(conn)
    .await?;
    Ok((objects > STOP_OBJECTS || bytes > STOP_BYTES).then_some(Stopped { objects, bytes }))
}

/// The time up to which a run of the purge at `now` takes objects: [`PURGE_MARGIN`] before it.
///
/// # Errors
/// `now` is at the start of time.
pub fn due_at(now: Timestamp) -> Result<Timestamp, StoreError> {
    now.checked_sub(PURGE_MARGIN)
        .map_err(|e| StoreError::Refused(format!("trash purge: {e}")))
}

/// Allows the purge to delete the objects whose period ended at or before `through`. An earlier release that went
/// further stays.
///
/// # Errors
/// The store.
pub async fn release(conn: &mut PgConnection, through: Timestamp) -> Result<(), StoreError> {
    let through = released_through(&mut *conn)
        .await?
        .map_or(through, |r| r.max(through));
    sqlx::query(
        "INSERT INTO install_settings (key, value, set_by) VALUES ($1, $2, 'platformd purge release') \
         ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value, set_by = EXCLUDED.set_by, set_at = now(), \
           version = install_settings.version + 1",
    )
    .bind(RELEASED_THROUGH_KEY)
    .bind(through.to_string())
    .execute(conn)
    .await?;
    Ok(())
}
