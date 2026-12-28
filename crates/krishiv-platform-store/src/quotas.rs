// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! A workspace's quotas of people and service principals (`quotas`, `quota_usage`). The one quota enforced is
//! [`PERSONAL_STORAGE`]: the bytes of the holder's personal schemas, over every catalog of the workspace.
//!
//! **The limit** of a holder is its own row of `quotas`; without one the default row (no holder); without that
//! the workspace setting `schema.personal_quota_bytes`. A null limit in a row is no limit.
//!
//! Every function runs in a workspace's transaction.

use sqlx::{PgConnection, Row};
use uuid::Uuid;

use crate::settings::personal_quota;

/// The quota on the bytes of a holder's personal schemas.
pub const PERSONAL_STORAGE: &str = "personal_storage";

/// Where a use stands against its limit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    /// Under 80% of the limit, or no limit.
    Ok,
    /// At 80% of the limit or more.
    Warned,
    /// At the limit or over it.
    Exceeded,
}

impl State {
    /// The state of `in_use` under `limit`.
    #[must_use]
    pub fn of(in_use: i64, limit: Option<i64>) -> Self {
        match limit {
            Some(limit) if in_use >= limit => Self::Exceeded,
            // A fifth of the limit or less is left.
            Some(limit) if limit - in_use <= limit / 5 => Self::Warned,
            _ => Self::Ok,
        }
    }

    /// The state as `quota_usage.state` names it.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Warned => "warned",
            Self::Exceeded => "exceeded",
        }
    }
}

/// The default limit of the workspace's holders that have no row of their own.
///
/// # Errors
/// The database failed.
pub async fn default_limit(conn: &mut PgConnection) -> Result<Option<i64>, sqlx::Error> {
    let row = sqlx::query("SELECT limit_value FROM quotas WHERE quota = $1 AND holder_id IS NULL")
        .bind(PERSONAL_STORAGE)
        .fetch_optional(&mut *conn)
        .await?;
    match row {
        Some(row) => row.try_get("limit_value"),
        None => personal_quota(conn).await,
    }
}

/// The limit of `holder` (module doc).
///
/// # Errors
/// The database failed.
pub async fn limit_of(conn: &mut PgConnection, holder: Uuid) -> Result<Option<i64>, sqlx::Error> {
    let row = sqlx::query("SELECT limit_value FROM quotas WHERE quota = $1 AND holder_id = $2")
        .bind(PERSONAL_STORAGE)
        .bind(holder)
        .fetch_optional(&mut *conn)
        .await?;
    match row {
        Some(row) => row.try_get("limit_value"),
        None => default_limit(conn).await,
    }
}

/// The bytes of the live personal schemas of `holder`.
///
/// # Errors
/// The database failed.
pub async fn in_use(conn: &mut PgConnection, holder: Uuid) -> Result<i64, sqlx::Error> {
    sqlx::query(
        "SELECT COALESCE(sum(schema_bytes), 0)::bigint AS bytes FROM schemas \
         WHERE personal_of = $1 AND deleted_at IS NULL",
    )
    .bind(holder)
    .fetch_one(conn)
    .await?
    .try_get("bytes")
}

/// Holds, until the transaction ends, every other change of the bytes of `holder`, whose personal schemas are
/// one a catalog: taken after the schema's lock.
///
/// # Errors
/// The database failed.
pub async fn lock(conn: &mut PgConnection, holder: Uuid) -> Result<(), sqlx::Error> {
    sqlx::query(
        "SELECT pg_advisory_xact_lock(hashtextextended(\
         'quota:' || current_setting('krishiv.workspace_id') || ':' || $1::text, 0))",
    )
    .bind(holder)
    .execute(conn)
    .await?;
    Ok(())
}

/// Writes what `holder` uses now, and its state, to `quota_usage`.
///
/// # Errors
/// The database failed.
pub async fn record(conn: &mut PgConnection, holder: Uuid) -> Result<(), sqlx::Error> {
    lock(conn, holder).await?;
    let used = in_use(conn, holder).await?;
    let state = State::of(used, limit_of(conn, holder).await?);
    sqlx::query(
        "INSERT INTO quota_usage (org_id, workspace_id, quota, holder_id, in_use, state) \
         VALUES (current_setting('krishiv.org_id')::uuid, current_setting('krishiv.workspace_id')::uuid, \
                 $1, $2, $3, $4) \
         ON CONFLICT (org_id, workspace_id, quota, holder_id) DO UPDATE \
         SET in_use = EXCLUDED.in_use, state = EXCLUDED.state, measured_at = now()",
    )
    .bind(PERSONAL_STORAGE)
    .bind(holder)
    .bind(used)
    .bind(state.name())
    .execute(conn)
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::State;

    #[test]
    fn warned_from_eighty_percent_and_exceeded_at_the_limit() {
        for (used, limit, state) in [
            (0, None, State::Ok),
            (i64::MAX, None, State::Ok),
            (79, Some(100), State::Ok),
            (80, Some(100), State::Warned),
            (99, Some(100), State::Warned),
            (100, Some(100), State::Exceeded),
            (101, Some(100), State::Exceeded),
            (0, Some(0), State::Exceeded),
            (0, Some(3), State::Ok),
        ] {
            assert_eq!(State::of(used, limit), state, "{used} of {limit:?}");
        }
    }
}
