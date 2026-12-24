// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The workspace settings that more than one module reads: the key and default each shares with
//! the settings routes, and its reader.

use sqlx::PgConnection;

/// The key of a personal schema's byte limit; its value is a byte count, or `null` for none.
pub const PERSONAL_QUOTA_KEY: &str = "schema.personal_quota_bytes";

/// [`PERSONAL_QUOTA_KEY`] where a workspace has not set it: 100 GB.
pub const DEFAULT_PERSONAL_QUOTA_BYTES: i64 = 100_000_000_000;

/// The byte limit of each personal schema of the transaction's workspace; `None` for no limit.
///
/// # Errors
/// The database failed, or the stored value is not a byte count.
pub async fn personal_quota(conn: &mut PgConnection) -> Result<Option<i64>, sqlx::Error> {
    // The value is JSON text: `null` becomes SQL's, and a missing row is another answer than that.
    let set: Option<Option<i64>> = sqlx::query_scalar(
        "SELECT (value::jsonb #>> '{}')::bigint FROM workspace_settings WHERE key = $1",
    )
    .bind(PERSONAL_QUOTA_KEY)
    .fetch_optional(conn)
    .await?;
    Ok(set.unwrap_or(Some(DEFAULT_PERSONAL_QUOTA_BYTES)))
}

/// The key of the most rows one download of a result has.
pub const DOWNLOAD_MAX_ROWS_KEY: &str = "results.download_max_rows";

/// [`DOWNLOAD_MAX_ROWS_KEY`] where a workspace has not set it.
pub const DEFAULT_DOWNLOAD_MAX_ROWS: i64 = 1_000_000;

/// The most rows a download of a result has in the transaction's workspace.
///
/// # Errors
/// The database failed, or the stored value is not a row count.
pub async fn download_max_rows(conn: &mut PgConnection) -> Result<i64, sqlx::Error> {
    let set: Option<Option<i64>> = sqlx::query_scalar(
        "SELECT (value::jsonb #>> '{}')::bigint FROM workspace_settings WHERE key = $1",
    )
    .bind(DOWNLOAD_MAX_ROWS_KEY)
    .fetch_optional(conn)
    .await?;
    Ok(set.flatten().unwrap_or(DEFAULT_DOWNLOAD_MAX_ROWS))
}
